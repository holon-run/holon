use super::*;
use crate::{
    runtime_db::{
        evidence::upsert_agent_identity_tx,
        input_evidence_snapshot::capture_input_evidence_seed_tx,
        migrations::{apply_migration, current_schema_version, ensure_migration_table, MIGRATIONS},
        tracing_test_support::run_tracing_test_in_child,
    },
    types::{AgentKind, AgentOwnership, AgentProfilePreset, AgentVisibility},
};
use rusqlite::Connection;
use serde_json::{json, Value};

const AT: &str = "2026-01-01T00:00:00.000Z";
const BOUNDARY: &str = "v130-fixture-boundary";

fn v129() -> Result<Connection> {
    let mut db = Connection::open_in_memory()?;
    db.execute_batch("PRAGMA foreign_keys=ON")?;
    ensure_migration_table(&db)?;
    for migration in MIGRATIONS.iter().filter(|m| m.version <= 129) {
        apply_migration(&mut db, migration)?;
    }
    db.execute(
        "INSERT INTO runtime_metadata (key,value,created_at,updated_at) VALUES(?1,?2,?3,?3)
         ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        params![UPGRADE_BOUNDARY_KEY, BOUNDARY, AT],
    )?;
    Ok(db)
}

fn upgrade(db: &mut Connection) -> Result<()> {
    apply_migration(db, MIGRATIONS.iter().find(|m| m.version == 130).unwrap())?;
    assert_eq!(current_schema_version(db)?, 130);
    Ok(())
}

fn legacy_scope(tx: &Transaction<'_>, agent: &str, inc: i64) -> Result<String> {
    let mut identity = AgentIdentityRecord::new(
        agent,
        AgentKind::Named,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    identity.incarnation = u64::try_from(inc)?;
    // Install registry facts without the live writer's fresh continuity binding.
    upsert_agent_identity_tx(tx, &identity)?;
    tx.execute(
        "DELETE FROM agent_episode_continuity
         WHERE agent_id = ?1 AND identity_incarnation = ?2 AND policy_version = 1",
        params![agent, inc],
    )?;
    let seed = format!("seed-{agent}");
    tx.execute(
        "INSERT INTO episode_continuity_seeds
         (seed_id,agent_id,policy_version,boundary_id,identity_incarnation,source_kind,
          roots_json,candidate_payloads_json,import_required,captured_at)
         VALUES (?1,?2,1,?3,?4,'upgrade_identity','{}','{}',0,?5)",
        params![seed, agent, BOUNDARY, inc, AT],
    )?;
    tx.execute(
        "INSERT INTO agent_episode_continuity VALUES(?1,?2,1,'legacy_adopted',?3,?4)",
        params![agent, inc, seed, AT],
    )?;
    Ok(seed)
}

fn fresh_scope(tx: &Transaction<'_>, agent: &str, inc: i64) -> Result<()> {
    let mut identity = AgentIdentityRecord::new(
        agent,
        AgentKind::Named,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    identity.incarnation = u64::try_from(inc)?;
    upsert_agent_identity_tx(tx, &identity)?;
    tx.execute(
        "INSERT OR REPLACE INTO agent_episode_continuity
         (agent_id,identity_incarnation,policy_version,mode,seed_id,bound_at)
         VALUES (?1,?2,1,'fresh_empty',NULL,?3)",
        params![agent, inc, AT],
    )?;
    Ok(())
}

fn fingerprint(payload: &str, turn_index: Option<i64>, digest: Option<&str>) -> Value {
    json!({
        "content_hash": null, "sequence": null, "turn_index": turn_index, "created_at": AT,
        "owner_kind": null, "owner_id": null, "revision_marker": "canonical_body",
        "payload_bytes": payload.len(), "related_turn_id": null, "frozen_payload_digest": digest,
    })
}

fn fixed(
    tx: &Transaction<'_>,
    seed: &str,
    family: &str,
    id: &str,
    frozen: &Value,
) -> Result<String> {
    let frozen = frozen.to_string();
    tx.execute(
        "INSERT INTO input_evidence_eligibility VALUES(?1,'upgrade',?2,?3,?4,1)",
        params![seed, family, id, frozen],
    )?;
    Ok(frozen)
}

fn capture(tx: &Transaction<'_>, seed: &str, digest: &str) -> Result<()> {
    tx.execute(
        "INSERT INTO input_evidence_captures VALUES(?1,'upgrade',1,1,?2)",
        params![seed, digest],
    )?;
    Ok(())
}

fn message(tx: &Transaction<'_>, agent: &str, id: &str) -> Result<()> {
    tx.execute(
        "INSERT INTO messages (evidence_id,agent_id,created_at,kind,payload_json)
         VALUES(?1,?2,?3,'operator','{}')",
        params![id, agent, AT],
    )?;
    Ok(())
}

fn ownership(
    db: &Connection,
    family: Family,
    id: &str,
) -> Result<(Option<i64>, Option<i64>, Option<i64>)> {
    let (table, key) = table(family);
    Ok(db.query_row(
        &format!(
            "SELECT identity_incarnation,input_evidence_revision,input_evidence_birth_seq
                  FROM {table} WHERE {key}=?1"
        ),
        [id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?)
}

#[test]
fn v130_keeps_negative_and_current_precedence_and_only_the_matching_birth() -> Result<()> {
    let mut db = v129()?;
    let tx = db.transaction()?;
    let seed = legacy_scope(&tx, "agent", 2)?;
    let digest = bytes_digest(b"{}");
    let f = fingerprint("{}", None, Some(&digest));
    let frozen = fixed(&tx, &seed, "message", "unshadowed", &f)?;
    let empty = bytes_digest(b"[]");
    capture(
        &tx,
        &seed,
        &bytes_digest(&serde_json::to_vec(&(
            vec![(
                Key::new(Family::Message, "unshadowed"),
                frozen,
                None::<String>,
            )],
            &empty,
            &empty,
        ))?),
    )?;
    for id in ["unshadowed", "live", "pruned", "prior-generation"] {
        message(&tx, "agent", id)?;
    }
    for (id, inc, revision, availability) in [
        ("live", 2, 8, "present"),
        ("pruned", 2, 9, "pruned"),
        ("prior-generation", 1, 10, "present"),
    ] {
        tx.execute(
            "INSERT INTO input_evidence_current
             (agent_id,identity_incarnation,family,record_id,revision,content_digest,fingerprint_json,
              availability,qualification,seed_id)
             VALUES ('agent',?1,'message',?2,?3,?4,?5,?6,'committed_writer',?7)",
            params![inc, id, revision, digest, fingerprint("{}", None, None).to_string(), availability, seed],
        )?;
    }
    tx.execute_batch(
        "INSERT INTO input_query_birth_cursors VALUES
           ('agent',1,90),('agent',2,40),('no:remaining-members',3,55),('empty',1,0);
         INSERT INTO input_query_birth_members VALUES ('agent',1,'message','live',90),
           ('agent',2,'message','live',30),('agent',2,'message','unshadowed',0);",
    )?;
    tx.commit()?;
    upgrade(&mut db)?;
    let mut statement = db.prepare(
        "SELECT scope_key,last_value FROM runtime_sequences
         WHERE domain='input_evidence_birth' ORDER BY scope_key",
    )?;
    let floors = statement
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    assert_eq!(
        floors,
        [
            ("1:agent".to_owned(), 90),
            ("1:empty".to_owned(), 0),
            ("2:agent".to_owned(), 40),
            ("3:no:remaining-members".to_owned(), 55),
        ]
    );
    assert_eq!(
        ownership(&db, Family::Message, "live")?,
        (Some(2), Some(8), Some(30))
    );
    assert_eq!(
        ownership(&db, Family::Message, "unshadowed")?,
        (Some(2), Some(1), None)
    );
    assert_eq!(
        ownership(&db, Family::Message, "pruned")?,
        (None, None, None)
    );
    assert_eq!(
        ownership(&db, Family::Message, "prior-generation")?,
        (None, None, None)
    );
    assert_eq!(db.query_row(
        "SELECT prune_revision FROM input_evidence_prune_tombstones
         WHERE agent_id='agent' AND identity_incarnation=2 AND family='message' AND record_id='pruned'",
        [], |r| r.get::<_, i64>(0),
    )?, 9);
    assert!(db
        .execute(
            "UPDATE messages SET identity_incarnation=2 WHERE evidence_id='pruned'",
            []
        )
        .is_err());
    for assignment in [
        "identity_incarnation=-1",
        "input_evidence_revision=NULL",
        "input_evidence_revision=0",
    ] {
        assert!(db
            .execute(
                &format!("UPDATE messages SET {assignment} WHERE evidence_id='live'"),
                []
            )
            .is_err());
    }
    assert!(db
        .execute(
            "UPDATE messages SET input_evidence_birth_seq=0 WHERE evidence_id='live'",
            []
        )
        .is_err());
    Ok(())
}

#[test]
fn v130_skips_bad_checkpoints_and_bad_members_without_losing_valid_neighbors() -> Result<()> {
    let mut db = v129()?;
    let tx = db.transaction()?;
    let missing = legacy_scope(&tx, "without-capture", 1)?;
    let mismatch = legacy_scope(&tx, "wrong-capture", 1)?;
    let mixed = legacy_scope(&tx, "some-drift", 1)?;
    let bad_first_import = legacy_scope(&tx, "bad-first-import", 1)?;
    let digest = bytes_digest(b"{}");
    let other_digest = bytes_digest(b"[]");
    for (agent, seed, id) in [
        ("without-capture", &missing, "missing"),
        ("wrong-capture", &mismatch, "mismatch"),
    ] {
        message(&tx, agent, id)?;
        fixed(
            &tx,
            seed,
            "message",
            id,
            &fingerprint("{}", None, Some(&digest)),
        )?;
    }
    // A mutable family must not allow a syntactically valid but wrong hash.
    tx.execute(
        "INSERT INTO turn_records (turn_id,turn_index,agent_id,created_at,payload_json)
         VALUES ('mismatch-turn',1,'wrong-capture',?1,'{}')",
        [AT],
    )?;
    fixed(
        &tx,
        &mismatch,
        "turn",
        "mismatch-turn",
        &fingerprint("{}", Some(1), Some(&digest)),
    )?;
    capture(&tx, &mismatch, &other_digest)?;
    tx.execute(
        "INSERT INTO episode_continuity_imports (seed_id,checkpoint_digest,roots_json,captured_at)
         VALUES(?1,?2,'{}',?3)",
        params![bad_first_import, digest, AT],
    )?;
    tx.execute(
        "INSERT INTO input_evidence_captures VALUES(?1,'first_import',1,0,?2)",
        params![bad_first_import, digest],
    )?;
    message(&tx, "bad-first-import", "mismatch-import")?;
    tx.execute(
        "INSERT INTO input_evidence_eligibility VALUES(?1,'first_import','message','mismatch-import',?2,1)",
        params![bad_first_import, fingerprint("{}", None, Some(&digest)).to_string()],
    )?;
    let mut manifest = vec![];
    for (id, frozen_index, frozen_digest) in [
        ("ok", 1, &digest),
        ("bad-member", 5, &digest),
        ("bad-body", 1, &other_digest),
    ] {
        tx.execute(
            "INSERT INTO turn_records (turn_id,turn_index,agent_id,created_at,payload_json)
             VALUES (?1,1,'some-drift',?2,'{}')",
            params![id, AT],
        )?;
        manifest.push((
            Key::new(Family::Turn, id),
            fixed(
                &tx,
                &mixed,
                "turn",
                id,
                &fingerprint("{}", Some(frozen_index), Some(frozen_digest)),
            )?,
            None::<String>,
        ));
    }
    message(&tx, "some-drift", "valid-message")?;
    let message_fingerprint = fingerprint("{}", None, Some(&digest));
    manifest.push((
        Key::new(Family::Message, "valid-message"),
        fixed(
            &tx,
            &mixed,
            "message",
            "valid-message",
            &message_fingerprint,
        )?,
        None,
    ));
    manifest.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    let empty = bytes_digest(b"[]");
    capture(
        &tx,
        &mixed,
        &bytes_digest(&serde_json::to_vec(&(manifest, &empty, &empty))?),
    )?;
    // The historical writer could not have sealed this unknown family.
    fixed(&tx, &mixed, "unknown", "bad-family", &message_fingerprint)?;
    tx.commit()?;
    upgrade(&mut db)?;
    assert_eq!(
        ownership(&db, Family::Turn, "ok")?,
        (Some(1), Some(1), None)
    );
    assert_eq!(
        ownership(&db, Family::Message, "valid-message")?,
        (Some(1), Some(1), None)
    );
    for (family, id) in [
        (Family::Turn, "bad-member"),
        (Family::Turn, "bad-body"),
        (Family::Turn, "mismatch-turn"),
        (Family::Message, "missing"),
        (Family::Message, "mismatch"),
        (Family::Message, "mismatch-import"),
    ] {
        assert_eq!(ownership(&db, family, id)?, (None, None, None));
    }
    let audit: String = db.query_row(
        "SELECT value FROM runtime_metadata WHERE key=?1",
        [AUDIT_KEY],
        |r| r.get(0),
    )?;
    let counts: Value = serde_json::from_str(&audit)?;
    assert_eq!(counts["skipped_records"], 3);
    assert_eq!(counts["skipped_captures"], 2);
    assert_eq!(counts["skipped_seeds"], 1);
    Ok(())
}

#[test]
fn v130_verifies_first_import_with_reused_execution_and_work_observations() -> Result<()> {
    let mut db = v129()?;
    let tx = db.transaction()?;
    let seed = legacy_scope(&tx, "agent", 1)?;
    message(&tx, "agent", "m")?;
    let roots = json!({
        "record_digests": {"message:m": bytes_digest(b"{}")},
        "work_item_ids": ["w"],
    })
    .to_string();
    tx.execute(
        "UPDATE episode_continuity_seeds SET roots_json=?2 WHERE seed_id=?1",
        params![seed, roots],
    )?;
    capture_input_evidence_seed_tx(&tx, &seed, "upgrade", true)?;
    tx.execute(
        "INSERT INTO episode_continuity_imports (seed_id,checkpoint_digest,roots_json,captured_at)
         VALUES(?1,?2,?3,?4)",
        params![seed, bytes_digest(roots.as_bytes()), roots, AT],
    )?;
    capture_input_evidence_seed_tx(&tx, &seed, "first_import", false)?;
    let digest: String = tx.query_row(
        "SELECT metadata_digest FROM input_evidence_captures
         WHERE seed_id=?1 AND capture_phase='first_import'",
        [&seed],
        |r| r.get(0),
    )?;
    let (source, work) = first_import_observations(&tx, &seed)?;
    let source_digest: String = tx.query_row(
        "SELECT content_digest FROM input_evidence_execution_seed_sources
         WHERE seed_id=?1 AND source_message_id='m' AND capture_phase='upgrade'",
        [&seed],
        |r| r.get(0),
    )?;
    assert_eq!(
        source,
        bytes_digest(&serde_json::to_vec(&[("m", source_digest)])?)
    );
    assert_eq!(work, bytes_digest(br#"[["w","absent"]]"#));
    assert!(capture_digest_matches_tx(
        &tx,
        &seed,
        "first_import",
        &digest
    )?);
    tx.commit()?;
    upgrade(&mut db)?;
    assert_eq!(
        ownership(&db, Family::Message, "m")?,
        (Some(1), Some(1), None)
    );
    Ok(())
}

#[test]
fn v130_propagates_sqlite_failure_and_rolls_back_schema_and_data() -> Result<()> {
    let mut db = v129()?;
    let tx = db.transaction()?;
    let seed = legacy_scope(&tx, "agent", 1)?;
    message(&tx, "agent", "m")?;
    let digest = bytes_digest(b"{}");
    tx.execute(
        "INSERT INTO input_evidence_current
         (agent_id,identity_incarnation,family,record_id,revision,content_digest,
          fingerprint_json,availability,qualification,seed_id)
         VALUES ('agent',1,'message','m',1,?1,?2,'present','committed_writer',?3)",
        params![digest, fingerprint("{}", None, None).to_string(), seed],
    )?;
    tx.execute(
        "INSERT INTO input_query_birth_cursors VALUES ('agent',1,9)",
        [],
    )?;
    tx.commit()?;
    db.execute_batch(
        "CREATE TRIGGER fixture_abort_v130_write BEFORE UPDATE ON messages
         BEGIN SELECT RAISE(ABORT,'fixture SQLite write error'); END;",
    )?;
    let migration = MIGRATIONS.iter().find(|m| m.version == 130).unwrap();
    let error = apply_migration(&mut db, migration).expect_err("fixture trigger must abort v130");
    assert!(format!("{error:#}").contains("fixture SQLite write error"));
    assert_eq!(current_schema_version(&db)?, 129);
    assert!(!db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name='input_evidence_prune_tombstones')",
        [],
        |r| r.get::<_, bool>(0),
    )?);
    assert!(!db.query_row(
        "SELECT EXISTS(SELECT 1 FROM runtime_sequences WHERE domain='input_evidence_birth')",
        [],
        |r| r.get::<_, bool>(0),
    )?);
    Ok(())
}

/// A schema-124 writer can be interrupted by the supported offline
/// `scheduler-recovery --apply` path while the runtime database still lives at
/// the old schema. Recovery rewrites the Attempt/WorkItem rows, so the frozen
/// InputEvidence fingerprint no longer matches the canonical row. Migration
/// 130 must keep the committed writer's ownership (canonical tables are
/// authoritative) and record the drift, instead of leaving a `present` but
/// unowned row that makes bootstrap fail with `NeedsPreparation`.
#[test]
fn v130_rebinds_drifted_committed_writer_for_bootstrap() -> Result<()> {
    use crate::{
        runtime::resident_input_evidence::InputEvidenceScope,
        runtime_db::input_evidence_snapshot::{
            prepare_input_evidence_snapshot_tx, InputEvidenceBootstrapSnapshot,
            InputEvidenceLoadRequest,
        },
        types::{
            AgentState, AgentStatus, AuthorityClass, MessageBody, MessageEnvelope, MessageKind,
            MessageOrigin, Priority, WorkItemExecutionBinding,
        },
    };

    let mut db = v129()?;
    let tx = db.transaction()?;
    fresh_scope(&tx, "agent", 1)?;
    let mut state = AgentState::new("agent");
    state.status = AgentStatus::AwakeIdle;
    state.current_turn_id = Some("turn-m".into());
    state.current_execution_binding = Some(WorkItemExecutionBinding {
        activation_id: Some("activation:message:m".into()),
        admission_provenance: None,
        source_message_id: "m".into(),
        turn_id: "turn-m".into(),
        owner: None,
        work_item_id: None,
        claimed_work_revision: None,
    });
    crate::runtime_db::evidence::upsert_agent_state_tx(&tx, &state)?;
    let payload = serde_json::to_string(&json!({
        "attempt_id": "activation:message:m",
        "agent_id": "agent",
        "source_message_id": "m",
        "input_projection": null,
        "source": {
            "identity": {"kind": "queue_message", "message_id": "m"},
            "generation": 1
        },
        "binding": {"kind": "agent", "agent_id": "agent", "attribution": {}},
        "provenance": {
            "origin": "operator",
            "trust": "operator_instruction",
            "priority": "normal",
            "correlation_id": null,
            "causation_id": null
        },
        "admitted_fences": {
            "source_revision": 1,
            "work_item_source_revision": null,
            "work_item_generation": null,
            "rejoin": null,
            "agent_control_revision": 1,
            "host_registry_revision": 1
        },
        "state": "open",
        "run_id": null,
        "turn_id": "turn-m",
        "recovery_of_attempt_id": null,
        "terminal_outcome_id": null,
        "admitted_at": AT,
        "terminal_at": null
    }))?;
    tx.execute(
        "INSERT INTO execution_protocol_attempts
         (agent_id,attempt_id,lifecycle_state,source_identity_json,source_generation,
          recovery_of_attempt_id,terminal_outcome_id,payload_json)
         VALUES ('agent','activation:message:m','open','{}',1,NULL,NULL,?1)",
        [&payload],
    )?;
    // The frozen proof predates the interruption transition.
    let stale = fingerprint(&payload, None, None);
    tx.execute(
        "UPDATE execution_protocol_attempts SET lifecycle_state='interrupted',
                payload_json=replace(payload_json,'\"state\":\"open\"','\"state\":\"interrupted\"')
         WHERE agent_id='agent' AND attempt_id='activation:message:m'",
        [],
    )?;
    let mut turn = crate::types::TurnRecord::new("agent", "turn-m", 1);
    turn.created_at = AT.parse()?;
    let turn_payload = serde_json::to_string(&turn)?;
    tx.execute(
        "INSERT INTO turn_records
         (turn_id,turn_index,agent_id,created_at,payload_json)
         VALUES ('turn-m',1,'agent',?1,?2)",
        params![AT, &turn_payload],
    )?;
    let mut source = MessageEnvelope::new(
        "agent",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text { text: "m".into() },
    );
    source.id = "m".into();
    source.created_at = AT.parse()?;
    let source_payload = serde_json::to_string(&source)?;
    tx.execute(
        "INSERT INTO messages (evidence_id,agent_id,created_at,kind,payload_json)
         VALUES ('m','agent',?1,'operator_prompt',?2)",
        params![AT, source_payload],
    )?;
    tx.execute(
        "INSERT INTO input_evidence_current
         (agent_id,identity_incarnation,family,record_id,revision,content_digest,
          fingerprint_json,availability,qualification,seed_id)
         VALUES ('agent',1,'message','m',1,?1,?2,'present','committed_writer',NULL)",
        params![
            bytes_digest(source_payload.as_bytes()),
            fingerprint(
                &source_payload,
                None,
                Some(&bytes_digest(source_payload.as_bytes()))
            )
            .to_string()
        ],
    )?;
    tx.execute(
        "INSERT INTO input_evidence_current
         (agent_id,identity_incarnation,family,record_id,revision,content_digest,
          fingerprint_json,availability,qualification,seed_id)
         VALUES ('agent',1,'turn','turn-m',1,?1,?2,'present','committed_writer',NULL)",
        params![
            bytes_digest(turn_payload.as_bytes()),
            fingerprint(
                &turn_payload,
                Some(1),
                Some(&bytes_digest(turn_payload.as_bytes()))
            )
            .to_string()
        ],
    )?;
    tx.execute(
        "INSERT INTO input_evidence_current
         (agent_id,identity_incarnation,family,record_id,revision,content_digest,
          fingerprint_json,availability,qualification,seed_id)
         VALUES ('agent',1,'attempt','activation:message:m',1,?1,?2,'present','committed_writer',NULL)",
        params![bytes_digest(payload.as_bytes()), stale.to_string()],
    )?;
    tx.commit()?;

    upgrade(&mut db)?;

    assert_eq!(
        ownership(&db, Family::Attempt, "activation:message:m")?,
        (Some(1), Some(1), None)
    );
    let disposition: String = db.query_row(
        "SELECT disposition FROM input_evidence_ownership_audit
         WHERE agent_id='agent' AND identity_incarnation=1
           AND family='attempt' AND record_id='activation:message:m'",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(disposition, "bound_drift");
    let raw_counts: String = db.query_row(
        "SELECT value FROM runtime_metadata WHERE key=?1",
        [AUDIT_KEY],
        |row| row.get(0),
    )?;
    let counts: Value = serde_json::from_str(&raw_counts)?;
    assert_eq!(counts["bound_drift"], 1);
    assert_eq!(counts["degraded_records"], 0);
    assert_eq!(counts["skipped_records"], 0);

    // This is the bootstrap read that previously returned NeedsPreparation
    // for the state's current execution binding.
    let scope = InputEvidenceScope {
        agent_id: "agent".into(),
        identity_incarnation: 1,
    };
    let request = InputEvidenceLoadRequest {
        query: None,
        selected_completion_brief_ids: Default::default(),
        interrupted_sources: Default::default(),
        windows: Vec::new(),
        mandatory_roots: [Key::new(Family::Attempt, "activation:message:m")]
            .into_iter()
            .collect(),
        record_limit: 1024,
        byte_limit: 1024 * 1024,
    };
    let tx = db.transaction()?;
    let snapshot = prepare_input_evidence_snapshot_tx(&tx, &scope, &request)?;
    tx.commit()?;
    assert!(matches!(
        snapshot,
        InputEvidenceBootstrapSnapshot::Current(_)
    ));
    Ok(())
}

/// `scheduler-recovery --apply` can settle a pre-v130 Attempt and create its
/// terminal Outcome before ownership columns exist. The Attempt evidence is
/// the writer proof; migration 130 must bind the Outcome it names even though
/// the old schema had no place to publish Outcome evidence.
#[test]
fn v130_binds_offline_recovery_outcome_without_legacy_evidence() -> Result<()> {
    if run_tracing_test_in_child()? {
        return Ok(());
    }
    let mut db = v129()?;
    let tx = db.transaction()?;
    fresh_scope(&tx, "agent", 1)?;
    let attempt_id = "activation:message:m";
    let outcome_id = "outcome:interrupted:activation:message:m";
    let attempt_payload = serde_json::to_string(&json!({
        "attempt_id": attempt_id,
        "agent_id": "agent",
        "admitted_at": AT,
        "state": "interrupted",
        "terminal_outcome_id": outcome_id,
    }))?;
    let outcome_payload = serde_json::to_string(&json!({
        "outcome_id": outcome_id,
        "attempt_id": attempt_id,
        "created_at": AT,
    }))?;
    tx.execute(
        "INSERT INTO execution_protocol_attempts
         (agent_id,attempt_id,lifecycle_state,source_identity_json,source_generation,
          recovery_of_attempt_id,terminal_outcome_id,payload_json)
         VALUES ('agent',?1,'interrupted','{}',1,NULL,?2,?3)",
        params![attempt_id, outcome_id, attempt_payload],
    )?;
    tx.execute(
        "INSERT INTO execution_protocol_outcomes
         (agent_id,outcome_id,attempt_id,payload_json)
         VALUES ('agent',?1,?2,?3)",
        params![outcome_id, attempt_id, outcome_payload],
    )?;
    let frozen = json!({
        "content_hash": null, "sequence": null, "turn_index": null, "created_at": AT,
        "owner_kind": null, "owner_id": null,
        "revision_marker": format!("interrupted:1:{outcome_id}:"),
        "payload_bytes": attempt_payload.len(), "related_turn_id": null,
    });
    tx.execute(
        "INSERT INTO input_evidence_current
         (agent_id,identity_incarnation,family,record_id,revision,content_digest,
          fingerprint_json,availability,qualification,seed_id)
         VALUES ('agent',1,'attempt',?1,1,?2,?3,'present','committed_writer',NULL)",
        params![
            attempt_id,
            bytes_digest(attempt_payload.as_bytes()),
            frozen.to_string()
        ],
    )?;
    tx.commit()?;

    let phases = progress::capture_phase_finishes(|| upgrade(&mut db))?;
    assert_eq!(
        phases,
        [
            ("tombstone_backfill".to_owned(), [0, 0, 0]),
            ("scope_backfill".to_owned(), [1, 1, 1]),
            ("recovery_outcome_backfill".to_owned(), [0, 1, 0]),
        ]
    );
    assert_eq!(
        ownership(&db, Family::Attempt, attempt_id)?,
        (Some(1), Some(1), None)
    );
    assert_eq!(
        ownership(&db, Family::Outcome, outcome_id)?,
        (Some(1), Some(1), None)
    );
    let disposition: String = db.query_row(
        "SELECT disposition FROM input_evidence_ownership_audit
         WHERE agent_id='agent' AND family='outcome' AND record_id=?1",
        [outcome_id],
        |row| row.get(0),
    )?;
    assert_eq!(disposition, "recovered");
    let raw_counts: String = db.query_row(
        "SELECT value FROM runtime_metadata WHERE key=?1",
        [AUDIT_KEY],
        |row| row.get(0),
    )?;
    let counts: Value = serde_json::from_str(&raw_counts)?;
    assert_eq!(counts["recovered_outcomes"], 1);
    assert_eq!(counts["bound_drift"], 0);
    assert_eq!(counts["degraded_records"], 0);
    Ok(())
}

/// An unprovable historical row cannot be rebound. It must not stay
/// `present` without canonical ownership; migration degrades it to a pruned,
/// auditable tombstone so bootstrap treats it as unavailable instead of
/// aborting the whole derived load.
#[test]
fn v130_degrades_present_evidence_without_canonical_row() -> Result<()> {
    let mut db = v129()?;
    let tx = db.transaction()?;
    fresh_scope(&tx, "agent", 1)?;
    tx.execute(
        "INSERT INTO input_evidence_current
         (agent_id,identity_incarnation,family,record_id,revision,content_digest,
          fingerprint_json,availability,qualification,seed_id)
         VALUES ('agent',1,'message','missing-message',3,?1,?2,'present','committed_writer',NULL)",
        params![
            bytes_digest(b"{}"),
            fingerprint("{}", None, Some(&bytes_digest(b"{}"))).to_string()
        ],
    )?;
    tx.commit()?;

    upgrade(&mut db)?;

    let (availability, prune_revision): (String, i64) = db.query_row(
        "SELECT c.availability,t.prune_revision
         FROM input_evidence_current c
         JOIN input_evidence_prune_tombstones t
           ON t.agent_id=c.agent_id AND t.identity_incarnation=c.identity_incarnation
          AND t.family=c.family AND t.record_id=c.record_id
         WHERE c.agent_id='agent' AND c.family='message' AND c.record_id='missing-message'",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    assert_eq!(availability, "pruned");
    assert_eq!(prune_revision, 3);
    let disposition: String = db.query_row(
        "SELECT disposition FROM input_evidence_ownership_audit
         WHERE agent_id='agent' AND family='message' AND record_id='missing-message'",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(disposition, "degraded");
    let raw_counts: String = db.query_row(
        "SELECT value FROM runtime_metadata WHERE key=?1",
        [AUDIT_KEY],
        |row| row.get(0),
    )?;
    let counts: Value = serde_json::from_str(&raw_counts)?;
    assert_eq!(counts["degraded_records"], 1);
    assert_eq!(counts["skipped_records"], 1);
    Ok(())
}

#[test]
fn streamed_seal_matches_sorted_manifest_with_and_without_attempt_proofs() -> Result<()> {
    let mut db = v129()?;
    let tx = db.transaction()?;
    let seed = legacy_scope(&tx, "agent", 1)?;
    let mut manifest = Vec::new();
    for (family, _, _) in TABLES.into_iter().rev() {
        for i in (0..256).rev() {
            let id = format!("历史\"{i}\n");
            let fingerprint = json!({"id":id}).to_string();
            tx.execute(
                "INSERT INTO input_evidence_eligibility VALUES (?1,'upgrade',?2,?3,?4,1)",
                params![seed, family.as_str(), id, fingerprint],
            )?;
            let proof = (family == Family::Attempt).then_some(r#"{"turn":"t"}"#);
            if let Some(value) = proof {
                tx.execute(
                    "INSERT INTO input_evidence_seed_attempt_turns VALUES (?1,'upgrade',?2,?3)",
                    params![seed, id, value],
                )?;
            }
            manifest.push((Key::new(family, id), fingerprint, proof));
        }
    }
    manifest.sort_by(|a, b| a.0.cmp(&b.0));
    let empty = bytes_digest(b"[]");
    for _ in 0..2 {
        let digest = bytes_digest(&serde_json::to_vec(&(&manifest, &empty, &empty))?);
        assert!(capture_digest_matches_tx(&tx, &seed, "upgrade", &digest)?);
        for entry in &mut manifest {
            entry.2 = None;
        }
    }
    tx.execute(
        "DELETE FROM input_evidence_eligibility WHERE family='brief'",
        [],
    )?;
    let digest = bytes_digest(&serde_json::to_vec(&(&manifest, &empty, &empty))?);
    assert!(!capture_digest_matches_tx(&tx, &seed, "upgrade", &digest)?);
    Ok(())
}
