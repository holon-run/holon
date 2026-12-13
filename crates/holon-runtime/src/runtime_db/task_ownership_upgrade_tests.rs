use super::*;
use crate::{
    runtime_db::migrations::{
        apply_migration, current_schema_version, ensure_migration_table, MIGRATIONS,
    },
    types::{
        AgentKind, AgentOwnership, AgentProfilePreset, AgentVisibility, TaskKind, TaskRecord,
        TaskStatus,
    },
};
use rusqlite::Connection;
use serde_json::{json, Value};

const AT: &str = "2026-01-01T00:00:00.000Z";
const BOUNDARY: &str = "v131-task-test-boundary";

fn v130() -> Result<Connection> {
    let mut db = Connection::open_in_memory()?;
    db.execute_batch("PRAGMA foreign_keys=ON")?;
    ensure_migration_table(&db)?;
    for migration in MIGRATIONS.iter().filter(|m| m.version <= 130) {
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
    apply_migration(db, MIGRATIONS.iter().find(|m| m.version == 131).unwrap())
}

fn identity(tx: &Transaction<'_>, agent: &str, incarnation: u64) -> Result<()> {
    let mut identity = AgentIdentityRecord::new(
        agent,
        AgentKind::Named,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    identity.incarnation = incarnation;
    tx.execute(
        "INSERT INTO agent_identities
         (agent_id,kind,visibility,ownership,profile_preset,status,created_at,updated_at,payload_json)
         VALUES(?1,'named','public','self_owned','public_named','active',?2,?2,?3)",
        params![agent, AT, serde_json::to_string(&identity)?],
    )?;
    Ok(())
}

fn task(tx: &Transaction<'_>, agent: &str, id: &str) -> Result<Pair> {
    let at = chrono::DateTime::parse_from_rfc3339(AT)?.to_utc();
    assert!(holon_storage::task::write_task_row_tx(
        tx,
        &TaskRecord {
            id: id.into(),
            agent_id: agent.into(),
            kind: TaskKind::CommandTask,
            status: TaskStatus::Completed,
            created_at: at,
            updated_at: at,
            parent_message_id: None,
            work_item_id: None,
            summary: Some(id.into()),
            detail: None,
            recovery: None,
        }
    )?);
    digests(tx, Family::Task, id)
}

fn settlement(tx: &Transaction<'_>, agent: &str, id: &str) -> Result<Pair> {
    let record = serde_json::from_value(json!({
        "result_identity": id,
        "agent_id": agent,
        "task_id": "native",
        "message_id": "m",
        "rejoin_generation": 1,
        "parent_turn_id": "turn",
        "task_status": "completed",
        "state": "persisted_pending",
        "created_at": AT,
        "updated_at": AT,
    }))?;
    assert!(holon_storage::task_result_settlement::insert_pending_tx(
        tx, &record
    )?);
    digests(tx, Family::Result, id)
}

fn digests(tx: &Transaction<'_>, family: Family, id: &str) -> Result<Pair> {
    let (table, key, _) = family.canonical();
    let projection = family.historical_projection(tx)?;
    let (payload, projected): Pair = tx.query_row(
        &format!("SELECT payload_json,{projection} FROM {table} WHERE {key}=?1"),
        [id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    Ok((
        bytes_digest(payload.as_bytes()),
        bytes_digest(projected.as_bytes()),
    ))
}

fn ownership(db: &Connection, family: Family, id: &str) -> Result<(Option<i64>, Option<i64>)> {
    let (table, key, _) = family.canonical();
    Ok(db.query_row(
        &format!(
            "SELECT identity_incarnation,task_publication_revision FROM {table} WHERE {key}=?1"
        ),
        [id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?)
}

fn alias(
    tx: &Transaction<'_>,
    scope: (&str, i64),
    family: Family,
    id: &str,
    revision: i64,
    digests: Option<&Pair>,
) -> Result<()> {
    tx.execute(
        "INSERT INTO task_domain_records VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
        params![
            scope.0,
            scope.1,
            family.name(),
            id,
            revision,
            if digests.is_some() {
                "present"
            } else {
                "pruned"
            },
            digests.map(|p| &p.0),
            digests.map(|p| &p.1),
        ],
    )?;
    Ok(())
}

fn audit(db: &Connection) -> Result<Value> {
    let value: String = db.query_row(
        "SELECT value FROM runtime_metadata WHERE key=?1",
        [AUDIT_KEY],
        |r| r.get(0),
    )?;
    Ok(serde_json::from_str(&value)?)
}

#[test]
fn v131_backfills_only_trusted_scoped_relations_for_pruned_tasks() -> Result<()> {
    let mut db = v130()?;
    let tx = db.transaction()?;
    let content = "a".repeat(64);
    let projection = "b".repeat(64);
    for (family, id, member_inc, valid_header) in [
        (Family::Task, "matched", 2, true),
        (Family::Task, "stale", 1, true),
        (Family::Task, "bad-parent", 2, false),
        (Family::Result, "settlement", 2, true),
    ] {
        alias(&tx, ("owner", 2), family, id, 23, None)?;
        let header = canonical_command_digest(&(
            id,
            Some(if valid_header { "parent" } else { "unsealed" }),
            &TaskStatus::Completed,
            &content,
            &projection,
        ))?;
        tx.execute(
            "INSERT INTO task_query_task_members(
                agent_id,identity_incarnation,task_id,content_digest,projection_digest,
                reply_message_id,created_at,parent_turn_id,task_status,header_digest)
             VALUES('owner',?1,?2,?3,?4,'reply',?5,'parent','completed',?6)",
            params![member_inc, id, content, projection, AT, header],
        )?;
    }
    tx.commit()?;

    upgrade(&mut db)?;
    for (id, reply, parent) in [
        ("matched", Some("reply"), Some("parent")),
        ("stale", None, None),
        ("bad-parent", Some("reply"), None),
        ("settlement", None, None),
    ] {
        let actual: (i64, Option<String>, Option<String>) = db.query_row(
            "SELECT prune_revision,reply_message_id,parent_turn_id FROM task_prune_tombstones
             WHERE agent_id='owner' AND identity_incarnation=2 AND record_id=?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        assert_eq!(
            (actual.0, actual.1.as_deref(), actual.2.as_deref()),
            (23, reply, parent),
            "{id}"
        );
    }
    assert_eq!(audit(&db)?["incomplete_task_relation_prunes"], 2);
    Ok(())
}

#[test]
fn v131_binds_scoped_tasks_and_results_and_preserves_owned_births() -> Result<()> {
    let mut db = v130()?;
    let tx = db.transaction()?;
    identity(&tx, "owner", 2)?;
    tx.execute(
        "INSERT INTO agent_episode_continuity VALUES('owner',1,1,'fresh_empty',NULL,?1),
                                                    ('owner',2,1,'fresh_empty',NULL,?1)",
        [AT],
    )?;
    for (inc, id) in [(2, "native"), (1, "stale"), (2, "pruned"), (2, "drifted")] {
        let pair = task(&tx, "owner", id)?;
        alias(&tx, ("owner", inc), Family::Task, id, 11, Some(&pair))?;
    }
    let pair = settlement(&tx, "owner", "settlement")?;
    alias(
        &tx,
        ("owner", 2),
        Family::Result,
        "settlement",
        13,
        Some(&pair),
    )?;
    alias(&tx, ("owner", 1), Family::Task, "pruned", 21, None)?;
    tx.execute_batch(
        "UPDATE tasks SET summary='changed' WHERE task_id='drifted';
         INSERT INTO task_query_birth_cursors VALUES('owner',2,100);
         INSERT INTO task_query_task_births VALUES('owner',2,'native',7),('owner',2,'pruned',9);",
    )?;
    tx.commit()?;
    // Legacy settlements can predate the optional command creation column.
    db.execute_batch("ALTER TABLE task_result_settlements DROP COLUMN command_creation_id")?;

    upgrade(&mut db)?;
    assert_eq!(ownership(&db, Family::Task, "native")?, (Some(2), Some(11)));
    assert_eq!(
        ownership(&db, Family::Result, "settlement")?,
        (Some(2), Some(13))
    );
    for id in ["stale", "pruned", "drifted"] {
        assert_eq!(ownership(&db, Family::Task, id)?, (None, None), "{id}");
    }
    let sequencing: (i64, Option<i64>, i64) = db.query_row(
        "SELECT (SELECT task_birth_seq FROM tasks WHERE task_id='native'),
                (SELECT task_birth_seq FROM tasks WHERE task_id='pruned'),
                (SELECT last_value FROM runtime_sequences WHERE domain='task_birth' AND scope_key='2:owner')",
        [],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    assert_eq!(sequencing, (7, None, 100));
    assert_eq!(audit(&db)?["skipped_records"], 1);
    Ok(())
}

#[derive(Clone, Copy)]
enum SeedCase {
    Healthy,
    MissingCheckpoint,
    BadCaptureDigest,
    InventoryCountDrift,
    InventoryDigestDrift,
}

fn fixed_seed(tx: &Transaction<'_>, agent: &str, case: SeedCase) -> Result<()> {
    identity(tx, agent, 3)?;
    let seed = format!("seed-{agent}");
    let inventory_id = format!("inventory-{agent}");
    let task_id = format!("task-{agent}");
    let eligible_id = format!("eligible-{agent}");
    let eligible_pair = task(tx, agent, &eligible_id)?;
    let pair = task(tx, agent, &task_id)?;
    let generation_digest = "4".repeat(64);
    let sealed_member = serde_json::to_vec(&json!([
        task_id,
        pair.0,
        pair.1,
        null,
        AT,
        AT,
        generation_digest,
        null,
        "completed",
        null,
    ]))?;
    let mut hash = Sha256::new();
    hash.update(u64::try_from(sealed_member.len())?.to_le_bytes());
    hash.update(&sealed_member);
    let inventory = Inventory {
        id: inventory_id,
        agent_id: agent.into(),
        task_count: if matches!(case, SeedCase::InventoryCountDrift) {
            2
        } else {
            1
        },
        message_count: 0,
        result_count: 0,
        task_table_observed: true,
        message_table_observed: true,
        result_table_observed: true,
        metadata_digest: format!("{:x}", hash.finalize()),
    };
    tx.execute(
        "INSERT INTO task_query_fixed_manifests
         (inventory_id,agent_id,task_count,task_observed,message_observed,result_observed,metadata_digest)
         VALUES(?1,?2,?3,1,1,1,?4)",
        params![inventory.id, agent, inventory.task_count, inventory.metadata_digest],
    )?;
    let row_status = if matches!(case, SeedCase::InventoryDigestDrift) {
        "failed"
    } else {
        "completed"
    };
    tx.execute(
        "INSERT INTO task_query_fixed_tasks
         (inventory_id,task_id,content_digest,projection_digest,created_at,generation_created_at,generation_digest,task_status)
         VALUES(?1,?2,?3,?4,?5,?5,?6,?7)",
        params![inventory.id, task_id, pair.0, pair.1, AT, generation_digest, row_status],
    )?;
    tx.execute(
        "UPDATE task_query_fixed_manifests SET sealed=1 WHERE inventory_id=?1",
        [&inventory.id],
    )?;
    let eligible_key = format!("task:{eligible_id}");
    let checkpoint = Checkpoint {
        policy_version: 1,
        query_inventory: Some(inventory),
        task_table_observed: true,
        result_table_observed: true,
        record_digests: BTreeMap::from([(eligible_key.clone(), eligible_pair.0.clone())]),
        projection_digests: BTreeMap::from([(eligible_key, eligible_pair.1.clone())]),
        unavailable_refs: BTreeSet::new(),
        terminal: None,
    };
    let digest = if matches!(case, SeedCase::BadCaptureDigest) {
        "0".repeat(64)
    } else {
        bytes_digest(&serde_json::to_vec(&checkpoint)?)
    };
    let roots = if matches!(case, SeedCase::MissingCheckpoint) {
        "{}".into()
    } else {
        json!({"task_domain_checkpoint": checkpoint}).to_string()
    };
    tx.execute(
        "INSERT INTO episode_continuity_seeds
         (seed_id,agent_id,policy_version,boundary_id,identity_incarnation,source_kind,
          roots_json,candidate_payloads_json,import_required,captured_at)
         VALUES(?1,?2,1,?3,3,'upgrade_identity',?4,'{}',0,?5)",
        params![seed, agent, BOUNDARY, roots, AT],
    )?;
    tx.execute(
        "INSERT INTO agent_episode_continuity VALUES(?1,3,1,'legacy_adopted',?2,?3)",
        params![agent, seed, AT],
    )?;
    tx.execute(
        "INSERT INTO task_domain_captures VALUES(?1,'upgrade',?2)",
        params![seed, digest],
    )?;
    tx.execute(
        "INSERT INTO task_domain_eligibility VALUES(?1,'upgrade','task',?2,'present',?3,?4)",
        params![seed, eligible_id, eligible_pair.0, eligible_pair.1],
    )?;
    Ok(())
}

#[test]
fn v131_skips_individual_bad_seeds_and_continues_with_healthy_proofs() -> Result<()> {
    let mut db = v130()?;
    let tx = db.transaction()?;
    let cases = [
        ("a-missing", SeedCase::MissingCheckpoint),
        ("b-bad-capture", SeedCase::BadCaptureDigest),
        ("c-count-drift", SeedCase::InventoryCountDrift),
        ("d-digest-drift", SeedCase::InventoryDigestDrift),
        ("z-healthy", SeedCase::Healthy),
    ];
    for (agent, case) in cases {
        fixed_seed(&tx, agent, case)?;
    }
    tx.commit()?;
    upgrade(&mut db)?;
    for (agent, case) in cases {
        let expected = if matches!(case, SeedCase::Healthy) {
            (Some(3), Some(1))
        } else {
            (None, None)
        };
        for prefix in ["eligible", "task"] {
            assert_eq!(
                ownership(&db, Family::Task, &format!("{prefix}-{agent}"))?,
                expected
            );
        }
    }
    assert_eq!(audit(&db)?["skipped_seeds"], 4);
    assert_eq!(audit(&db)?["fixed"], 2);
    Ok(())
}

#[test]
fn v131_rolls_back_on_sqlite_read_or_write_failures() -> Result<()> {
    for sql_failure in ["read", "write"] {
        let mut db = v130()?;
        if sql_failure == "read" {
            let tx = db.transaction()?;
            fixed_seed(&tx, "healthy", SeedCase::Healthy)?;
            tx.commit()?;
            db.execute("DROP TABLE IF EXISTS task_domain_seed_recovery_current", [])?;
        } else {
            db.execute_batch(
                "INSERT INTO task_query_birth_cursors VALUES('owner',2,7);
                 CREATE TRIGGER reject_task_birth_floor BEFORE INSERT ON runtime_sequences
                 WHEN NEW.domain='task_birth'
                 BEGIN SELECT RAISE(ABORT, 'task birth sequence write failed'); END;",
            )?;
        }
        let error = upgrade(&mut db).unwrap_err();
        assert!(
            matches!(
                error.downcast_ref::<rusqlite::Error>(),
                Some(rusqlite::Error::SqliteFailure(..))
            ),
            "{sql_failure}: {error:#}"
        );
        assert_eq!(current_schema_version(&db)?, 130);
        assert!(db.prepare("SELECT task_birth_seq FROM tasks").is_err());
        assert!(db
            .prepare("SELECT prune_revision FROM task_prune_tombstones")
            .is_err());
    }
    Ok(())
}

#[test]
fn v131_latest_present_proof_overrides_both_upgrade_and_inventory() -> Result<()> {
    let mut db = v130()?;
    let tx = db.transaction()?;
    fixed_seed(&tx, "owner", SeedCase::Healthy)?;
    // The imported proofs were sealed correctly, but no longer match the
    // canonical bodies. Falling back to either older proof would bind them.
    let keys = ["task:eligible-owner", "task:task-owner"];
    let digests: BTreeMap<_, _> = keys.map(|key| (key.to_owned(), "0".repeat(64))).into();
    let checkpoint = Checkpoint {
        policy_version: 1,
        query_inventory: None,
        task_table_observed: true,
        result_table_observed: true,
        record_digests: digests.clone(),
        projection_digests: digests,
        unavailable_refs: BTreeSet::new(),
        terminal: None,
    };
    let roots = json!({"task_domain_checkpoint":checkpoint}).to_string();
    tx.execute(
        "INSERT INTO episode_continuity_imports (seed_id,checkpoint_digest,roots_json,captured_at)
                VALUES('seed-owner',?1,?2,?3)",
        params![bytes_digest(roots.as_bytes()), roots, AT],
    )?;
    tx.execute(
        "INSERT INTO task_domain_captures VALUES('seed-owner','first_import',?1)",
        [bytes_digest(&serde_json::to_vec(&checkpoint)?)],
    )?;
    for id in ["eligible-owner", "task-owner"] {
        tx.execute("INSERT INTO task_domain_eligibility VALUES('seed-owner','first_import','task',?1,'present',?2,?2)",
                  params![id,"0".repeat(64)])?;
    }
    tx.commit()?;
    upgrade(&mut db)?;
    for id in ["eligible-owner", "task-owner"] {
        assert_eq!(ownership(&db, Family::Task, id)?, (None, None));
    }
    assert_eq!(audit(&db)?["skipped_records"], 2);
    assert_eq!(audit(&db)?["skipped_seeds"], 0);
    Ok(())
}
