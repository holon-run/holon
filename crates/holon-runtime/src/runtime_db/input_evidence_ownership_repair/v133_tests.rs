use super::{tests::*, *};
use holon_storage::migrations::{
    self, RuntimeBackfill, MIGRATIONS, RETIRED_SHADOW_QUALIFICATION_TABLES,
    RETIRED_SHADOW_QUALIFICATION_VIEWS,
};
use rusqlite::{types::Value, Connection, StatementStatus};

const SEED: &str = "stale-seed";
const OTHER: &str = "other-agent";

fn legacy_query() -> String {
    COLD_RECLAIM_QUERY
        .replace(" INDEXED BY input_native_known_current", "")
        .replace(" INDEXED BY input_native_known_birth", "")
}

fn check_repaired_indexes(tx: &Transaction<'_>, step: RuntimeBackfill<'_>) -> Result<()> {
    let RuntimeBackfill::RetireShadowQualificationTables(progress) = step else {
        unreachable!("only v133 is applied")
    };
    reclaim_tx(tx, progress, &EvidencePass::default())?;
    for index in ["input_native_known_current", "input_native_known_birth"] {
        let key: String = tx.query_row(
            "SELECT group_concat(name,',') FROM
             (SELECT name FROM pragma_index_xinfo(?1) WHERE key=1 ORDER BY seqno)",
            [index],
            |r| r.get(0),
        )?;
        assert_eq!(key, "family,record_id", "{index}");
    }
    Ok(())
}

fn seed_v132_cold_fixture(db: &mut Connection) -> Result<AgentIdentityRecord> {
    let identity = seed_v132_stale_seal_fixture(db)?;
    let owner = params![identity.agent_id, identity.incarnation, OTHER];
    let tx = db.transaction()?;
    tx.execute(
        "INSERT INTO input_query_birth_cursors VALUES (?1,?2+1,3), (?3,1,3)",
        owner,
    )?;
    for (number, name) in [
        "cold-shared",
        "cold-other-generation",
        "cold-pruned",
        "cold-unproven",
        "cold-own-current",
    ]
    .into_iter()
    .enumerate()
    {
        let sequence = 100 + i64::try_from(number)?;
        tx.execute(
            "INSERT INTO messages(evidence_id,agent_id,created_at,kind,payload_json,message_seq)
             VALUES (?1,?2,'2026-01-01T00:00:00Z','operator','{}',?3)",
            params![name, identity.agent_id, sequence],
        )?;
        let fingerprint = serde_json::json!({
            "created_at": "2026-01-01T00:00:00Z",
            "sequence": sequence,
            "revision_marker": "canonical_body",
            "payload_bytes": 2,
            "frozen_payload_digest": if name == "cold-unproven" {
                "0".repeat(64)
            } else {
                bytes_digest(b"{}")
            },
        })
        .to_string();
        tx.execute(
            "INSERT INTO input_evidence_eligibility VALUES (?1,'upgrade','message',?2,?3,1)",
            params![SEED, name, fingerprint],
        )?;
    }
    tx.execute(
        "INSERT INTO input_query_birth_members VALUES
         (?1,?2,'message','cold-shared',3),
         (?1,?2+1,'message','cold-other-generation',1),
         (?3,1,'message','cold-shared',1)",
        owner,
    )?;
    tx.execute(
        "INSERT INTO input_evidence_current
         (agent_id,identity_incarnation,family,record_id,revision,content_digest,fingerprint_json,
          availability,qualification,seed_id)
         VALUES (?3,1,'message','cold-shared',1,'','{}','present','committed_writer',NULL),
                (?1,?2,'message','cold-own-current',1,'','{}','present','committed_writer',NULL)",
        owner,
    )?;
    tx.execute(
        "INSERT INTO input_evidence_prune_tombstones
         (agent_id,identity_incarnation,family,record_id,prune_revision)
         VALUES (?1,?2,'message','cold-pruned',55)",
        params![identity.agent_id, identity.incarnation],
    )?;
    tx.commit()?;
    Ok(identity)
}

fn candidates(
    db: &Connection,
    sql: &str,
    identity: &AgentIdentityRecord,
) -> Result<(Vec<String>, i32)> {
    let mut statement = db.prepare(sql)?;
    let matches = statement
        .query_map(
            params![SEED, identity.agent_id, identity.incarnation],
            |row| row.get(1),
        )?
        .collect::<rusqlite::Result<_>>()?;
    Ok((matches, statement.get_status(StatementStatus::VmStep)))
}

fn eqp(db: &Connection, sql: &str, identity: &AgentIdentityRecord) -> Result<Vec<String>> {
    Ok(db
        .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))?
        .query_map(
            params![SEED, identity.agent_id, identity.incarnation],
            |row| row.get(3),
        )?
        .collect::<rusqlite::Result<_>>()?)
}

#[test]
fn v133_cold_probes_use_two_key_seeks_with_or_without_statistics() -> Result<()> {
    let mut db = Connection::open_in_memory()?;
    let identity = seed_v132_cold_fixture(&mut db)?;
    let previous = legacy_query();
    let (keys, initial_steps) = candidates(&db, COLD_RECLAIM_QUERY, &identity)?;
    assert_eq!(
        keys,
        ["cold-pruned", "cold-shared", "cold-unproven"],
        "another agent's current/birth do not exclude a shared key, while same-agent current \
         and other-incarnation birth do"
    );
    let (old_keys, initial_old_steps) = candidates(&db, &previous, &identity)?;
    assert_eq!(keys, old_keys);

    // Scale unrelated rows for the same hot agent without growing candidates.
    // Use birth_seq=0 for historical unsequenced rows.
    db.execute(
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<8192)
         INSERT INTO input_evidence_current
          (agent_id,identity_incarnation,family,record_id,revision,content_digest,
           fingerprint_json,availability,qualification)
         SELECT ?1,?2,'message','unrelated-'||i,1,'','{}','present','committed_writer' FROM n",
        params![identity.agent_id, identity.incarnation],
    )?;
    db.execute(
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<8192)
         INSERT INTO input_query_birth_members
         SELECT ?1,?2+1,'message','unrelated-'||i,0 FROM n",
        params![identity.agent_id, identity.incarnation],
    )?;
    let (hot_keys, hot_steps) = candidates(&db, COLD_RECLAIM_QUERY, &identity)?;
    assert_eq!(hot_keys, keys);
    // The presence of unrelated index entries may change a few boundary
    // instructions, but the cost cannot scale with the hot agent's rows.
    assert!(
        hot_steps <= initial_steps + 16,
        "{initial_steps}->{hot_steps}"
    );
    let (hot_old_keys, hot_old_steps) = candidates(&db, &previous, &identity)?;
    assert_eq!(hot_old_keys, keys);
    eprintln!(
        "SQLite {}: hot agent 8,192 extra rows per inner table; old {initial_old_steps}->{hot_old_steps} \
         VM steps, fixed {initial_steps}->{hot_steps} VM steps\nOld EQP: {:?}",
        rusqlite::version(),
        eqp(&db, &previous, &identity)?,
    );
    assert!(hot_old_steps > initial_old_steps * 10);

    for statistics in [false, true] {
        if statistics {
            db.execute_batch("ANALYZE")?; // Fixture only; production never analyzes.
        }
        let plan = eqp(&db, COLD_RECLAIM_QUERY, &identity)?;
        eprintln!("Statistics={statistics}; fixed EQP: {plan:?}");
        for (alias, index) in [
            ("c", "input_native_known_current"),
            ("b", "input_native_known_birth"),
        ] {
            let probes: Vec<_> = plan
                .iter()
                .filter(|step| {
                    step.starts_with(&format!("SCAN {alias} "))
                        || step.as_str() == format!("SCAN {alias}")
                        || step.starts_with(&format!("SEARCH {alias} "))
                })
                .collect();
            assert!(!probes.is_empty(), "{index} absent: {plan:?}");
            for step in probes {
                assert!(
                    step.starts_with(&format!("SEARCH {alias} "))
                        && step.contains(index)
                        && step.contains("family=?")
                        && step.contains("record_id=?"),
                    "{index} not a two-key equality probe: {step}"
                );
            }
        }
        assert_eq!(candidates(&db, COLD_RECLAIM_QUERY, &identity)?.0, keys);
    }
    Ok(())
}

fn retirement(db: &Connection) -> Result<Vec<(bool, String)>> {
    RETIRED_SHADOW_QUALIFICATION_TABLES
        .iter()
        .chain(RETIRED_SHADOW_QUALIFICATION_VIEWS)
        .map(|&name| {
            Ok((
                db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name=?1)",
                    [name],
                    |row| row.get(0),
                )?,
                name.to_owned(),
            ))
        })
        .collect()
}

fn ledger(db: &Connection) -> Result<i64> {
    Ok(db.query_row(
        "SELECT count(*) FROM schema_migrations WHERE version=133",
        [],
        |r| r.get(0),
    )?)
}

fn ownership_snapshot(db: &Connection) -> Result<Vec<Vec<Value>>> {
    let mut result = Vec::new();
    for (family, table, key) in TABLES {
        let mut stmt = db.prepare(&format!(
            "SELECT ?1,agent_id,{key},identity_incarnation,input_evidence_revision,
                    input_evidence_birth_seq FROM {table} ORDER BY agent_id,{key}"
        ))?;
        result.extend(
            stmt.query_map([family.as_str()], |row| {
                (0..6).map(|i| row.get(i)).collect()
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?,
        );
    }
    for sql in [
        "SELECT agent_id,identity_incarnation,family,record_id,evidence_revision,disposition,reason
         FROM input_evidence_ownership_audit ORDER BY 1,2,3,4,5,6,7",
        "SELECT agent_id,identity_incarnation,family,record_id,prune_revision
         FROM input_evidence_prune_tombstones ORDER BY 1,2,3,4",
    ] {
        let mut stmt = db.prepare(sql)?;
        let columns = stmt.column_count();
        result.extend(
            stmt.query_map([], |row| (0..columns).map(|i| row.get(i)).collect())?
                .collect::<rusqlite::Result<Vec<_>>>()?,
        );
    }
    Ok(result)
}

fn v133() -> &'static migrations::Migration {
    MIGRATIONS.iter().find(|m| m.version == 133).unwrap()
}

fn legacy_reclaim(tx: &Transaction<'_>, step: RuntimeBackfill<'_>) -> Result<()> {
    let RuntimeBackfill::RetireShadowQualificationTables(progress) = step else {
        unreachable!("only v133 is applied")
    };
    reclaim_before_shadow_drop_with_query(tx, progress, &legacy_query(), &EvidencePass::default())
}

fn fail_after_reclaim(tx: &Transaction<'_>, step: RuntimeBackfill<'_>) -> Result<()> {
    let RuntimeBackfill::RetireShadowQualificationTables(progress) = step else {
        unreachable!("only v133 is applied")
    };
    reclaim_tx(tx, progress, &EvidencePass::default())?;
    let (owner, _, _) = message_owner(tx, "cold-shared")?;
    assert_eq!(owner, Some(1), "fault must run after successful reclaim");
    anyhow::bail!("injected after v133 reclaim")
}

type Owner = (Option<i64>, Option<i64>, Option<i64>);

fn message_owner(db: &Connection, id: &str) -> Result<Owner> {
    Ok(db.query_row(
        "SELECT identity_incarnation,input_evidence_revision,input_evidence_birth_seq
         FROM messages WHERE evidence_id=?1",
        [id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?)
}

#[test]
fn v133_matches_legacy_and_both_fault_points_rollback_on_reopen() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let seed_path = dir.path().join("v132.sqlite");
    let mut source = Connection::open(&seed_path)?;
    seed_v132_cold_fixture(&mut source)?;
    // This historical retirement target is absent from a freshly migrated
    // v132 database; seed it so both its DROP and rollback are exercised.
    source.execute_batch("CREATE TABLE scheduling_domain_eligibility (legacy_key TEXT)")?;
    let before = ownership_snapshot(&source)?;
    let shadows = retirement(&source)?;
    assert_eq!(RETIRED_SHADOW_QUALIFICATION_TABLES.len(), 49);
    assert_eq!(RETIRED_SHADOW_QUALIFICATION_VIEWS.len(), 1);
    assert!(shadows.iter().all(|(present, _)| *present), "{shadows:?}");
    drop(source);

    let copy = |name| -> Result<_> {
        let path = dir.path().join(name);
        std::fs::copy(&seed_path, &path)?;
        Ok(path)
    };
    let mut old = Connection::open(copy("legacy.sqlite")?)?;
    old.execute_batch("PRAGMA foreign_keys=ON")?;
    migrations::apply_migration(&mut old, v133(), legacy_reclaim)?;
    let mut new = Connection::open(copy("new.sqlite")?)?;
    new.execute_batch("PRAGMA foreign_keys=ON")?;
    migrate_through(&mut new, 133)?;
    let after = ownership_snapshot(&new)?;
    assert_eq!(ownership_snapshot(&old)?, after);
    assert_eq!(
        message_owner(&new, "cold-shared")?,
        (Some(1), Some(1), Some(3))
    );
    for id in [
        "cold-other-generation",
        "cold-pruned",
        "cold-unproven",
        "cold-own-current",
    ] {
        assert_eq!(message_owner(&new, id)?.0, None, "{id}");
    }
    let retired = retirement(&new)?;
    assert!(retired.iter().all(|(present, _)| !present), "{retired:?}");
    assert_eq!(ledger(&new)?, 1);

    for (scenario, reason) in [
        ("after-reclaim.sqlite", "injected after v133 reclaim"),
        ("before-register.sqlite", "injected before v133 register"),
    ] {
        let path = copy(scenario)?;
        let mut db = Connection::open(&path)?;
        db.execute_batch("PRAGMA foreign_keys=ON")?;
        let error = if scenario == "after-reclaim.sqlite" {
            migrations::apply_migration(&mut db, v133(), fail_after_reclaim).unwrap_err()
        } else {
            // The ledger trigger fires after DROP, in the same migration. Assert
            // the shadow is already gone inside the write transaction.
            db.execute_batch(
                "CREATE TEMP TRIGGER fail_v133_register BEFORE INSERT ON main.schema_migrations
                 WHEN NEW.version=133 BEGIN
                     SELECT CASE WHEN EXISTS (
                       SELECT 1 FROM main.sqlite_schema WHERE name='input_evidence_current'
                     ) THEN RAISE(ABORT,'shadow exists at registration') END;
                     SELECT RAISE(ABORT,'injected before v133 register');
                 END;",
            )?;
            migrate_through(&mut db, 133).unwrap_err()
        };
        assert!(format!("{error:#}").contains(reason), "{error:#}");
        drop(db);

        let mut reopened = Connection::open(&path)?;
        reopened.execute_batch("PRAGMA foreign_keys=ON")?;
        assert_eq!(ledger(&reopened)?, 0, "{scenario}");
        assert_eq!(retirement(&reopened)?, shadows, "{scenario}");
        assert_eq!(ownership_snapshot(&reopened)?, before, "{scenario}");
        migrate_through(&mut reopened, 133)?;
        assert_eq!(retirement(&reopened)?, retired);
        assert_eq!(ownership_snapshot(&reopened)?, after);
        // Explicitly present the same migration to the public runner after reopen.
        drop(reopened);
        let mut reopened = Connection::open(&path)?;
        migrations::apply_migration(&mut reopened, v133(), |_, _| {
            unreachable!("registered v133 must not rerun")
        })?;
        assert_eq!(ledger(&reopened)?, 1);
    }
    Ok(())
}

#[test]
fn v133_restores_missing_indexes_only_when_cold_branch_applies() -> Result<()> {
    for ddl in [
        "DROP INDEX input_native_known_current",
        "DROP INDEX input_native_known_birth",
        "DROP INDEX input_native_known_current; DROP INDEX input_native_known_birth",
    ] {
        let mut db = Connection::open_in_memory()?;
        seed_v132_cold_fixture(&mut db)?;
        db.execute_batch(ddl)?;
        migrations::apply_migration(&mut db, v133(), check_repaired_indexes)?;
        assert_eq!(
            message_owner(&db, "cold-shared")?,
            (Some(1), Some(1), Some(3)),
            "{ddl}"
        );
        assert!(db.query_row(
            "SELECT NOT EXISTS(SELECT 1 FROM sqlite_schema
             WHERE name IN ('input_native_known_current','input_native_known_birth'))",
            [],
            |r| r.get::<_, bool>(0),
        )?);
    }

    let mut db = Connection::open_in_memory()?;
    seed_v132_cold_fixture(&mut db)?;
    db.execute_batch(
        "DROP VIEW input_evidence_seed_membership;
         DROP INDEX input_native_known_birth;
         CREATE INDEX input_native_known_birth ON input_query_birth_members(agent_id)",
    )?;
    migrate_through(&mut db, 133)?;
    assert_eq!(message_owner(&db, "msg-valid")?.0, Some(1));
    assert_eq!(message_owner(&db, "cold-shared")?.0, None);
    assert_eq!(ledger(&db)?, 1);
    Ok(())
}

#[test]
fn v133_incompatible_indexes_fail_closed_and_rollback_index_repair() -> Result<()> {
    use V133IndexValidationError::{WrongIndexKey, WrongIndexTarget};

    for (ddl, reason) in [
        ("CREATE INDEX input_native_known_birth ON input_query_birth_cursors(agent_id)", WrongIndexTarget),
        ("CREATE INDEX input_native_known_birth ON input_query_birth_members(agent_id)", WrongIndexKey),
        ("CREATE INDEX input_native_known_birth ON input_query_birth_members(family,record_id) WHERE birth_seq>0", WrongIndexKey),
    ] {
        let mut db = Connection::open_in_memory()?;
        seed_v132_cold_fixture(&mut db)?;
        let before = ownership_snapshot(&db)?;
        let shadows = retirement(&db)?;
        db.execute_batch("DROP INDEX input_native_known_current; DROP INDEX input_native_known_birth")?;
        db.execute_batch(ddl)?;
        let error = migrate_through(&mut db, 133).unwrap_err();
        assert!(
            format!("{error:#}").contains("v133 cold reclaim index input_native_known_birth"),
            "{ddl}: {error:#}"
        );
        assert_eq!(
            error.downcast_ref::<V133IndexValidationError>(),
            Some(&reason),
            "{ddl}: {error:#}"
        );
        assert_eq!(ownership_snapshot(&db)?, before);
        assert_eq!(retirement(&db)?, shadows);
        assert_eq!(ledger(&db)?, 0);
        assert!(!db.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='input_native_known_current')",
            [],
            |r| r.get::<_, bool>(0),
        )?);
    }
    Ok(())
}

#[test]
fn direct_and_resumed_upgrades_match_standalone_reclaim() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("v129.sqlite");
    let mut source = Connection::open(&path)?;
    seed_v129_stale_seal_fixture(&mut source)?;
    drop(source);
    // Use identical historical payloads and timestamps for every upgrade.
    let copy = |name: &str| -> Result<_> {
        let dest = dir.path().join(name);
        std::fs::copy(&path, &dest)?;
        let db = Connection::open(dest)?;
        db.execute_batch("PRAGMA foreign_keys=ON")?;
        Ok(db)
    };
    let pre_retirement = crate::runtime_db::migrations::DEAD_LEGACY_TABLES_RETIREMENT_VERSION - 1;
    let mut reference = copy("reference")?;
    migrate_through(&mut reference, pre_retirement)?;
    let expected = ownership_snapshot(&reference)?;
    for version in 129..=132 {
        let mut db = copy(&format!("from-{version}"))?;
        migrate_through(&mut db, version)?;
        if matches!(version, 130 | 131) {
            db.execute_batch(
                "CREATE TEMP TRIGGER reject_transient_prunes
                BEFORE INSERT ON input_evidence_prune_tombstones
                WHEN NEW.record_id IN ('msg-valid','brief-valid','tool-hashless')
                BEGIN SELECT RAISE(ABORT,'transient v132 tombstone'); END;",
            )?;
        }
        crate::runtime_db::migrations::migrate_to_version(&mut db, pre_retirement)?;
        assert_eq!(ownership_snapshot(&db)?, expected, "from v{version}");
        crate::runtime_db::migrations::migrate(&mut db)?;
        for table in crate::runtime_db::migrations::RETIRED_DEAD_LEGACY_TABLES {
            let present: bool = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name=?1)",
                [table],
                |row| row.get(0),
            )?;
            assert!(!present, "from v{version}: {table} must be retired");
        }
        assert_eq!(ledger(&db)?, 1);
        assert_eq!(retirement(&db)?, retirement(&reference)?);
    }
    Ok(())
}

#[test]
fn external_commit_invalidates_completed_repair_before_shadow_drop() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("concurrent.sqlite");
    let mut db = Connection::open(&path)?;
    seed_v129_stale_seal_fixture(&mut db)?;
    let mut pass = EvidencePass {
        consolidate: true,
        ..Default::default()
    };
    for migration in MIGRATIONS
        .iter()
        .filter(|m| (130..=133).contains(&m.version))
    {
        migrations::apply_migration(&mut db, migration, |tx, step| {
            crate::runtime_db::migrations::apply_runtime_backfill(tx, step, &mut pass)
        })?;
        if migration.version == 132 {
            assert_eq!(message_owner(&db, "msg-valid")?.1, Some(5));
            let other = Connection::open(&path)?;
            other.execute(
                "UPDATE messages SET identity_incarnation=NULL,input_evidence_revision=NULL,
                           input_evidence_birth_seq=NULL WHERE evidence_id='msg-valid'",
                [],
            )?;
        }
    }
    assert_eq!(message_owner(&db, "msg-valid")?.1, Some(5));
    Ok(())
}
