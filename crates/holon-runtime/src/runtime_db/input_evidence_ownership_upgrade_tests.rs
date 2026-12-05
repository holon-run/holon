use super::*;
use crate::{
    runtime_db::{
        input_evidence_snapshot::capture_input_evidence_seed_tx,
        migrations::{apply_migration, current_schema_version, ensure_migration_table, MIGRATIONS},
        AGENT_REGISTRY_MATERIAL,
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
    AGENT_REGISTRY_MATERIAL
        .upsert_agent_identity_tx(tx, &identity, |name| Ok(crate::types::agent_name_key(name)))?;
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
    assert_eq!(source[0].0, "m");
    assert_eq!(work, [("w".to_owned(), "absent".to_owned())]);
    validate_capture_digest(&tx, &seed, "first_import", &digest)?;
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
