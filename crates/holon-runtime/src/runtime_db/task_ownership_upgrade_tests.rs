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
    for (family, id) in [
        (Family::Task, "matched"),
        (Family::Task, "wrong-scope"),
        (Family::Task, "missing"),
        (Family::Task, "no-relations"),
        (Family::Task, "bad-parent"),
        (Family::Task, "bad-reply"),
        (Family::Result, "settlement"),
    ] {
        alias(&tx, ("owner", 2), family, id, 23, None)?;
    }

    let content = "a".repeat(64);
    let projection = "b".repeat(64);
    for (owner, inc, id, reply, parent) in [
        ("owner", 2, "matched", Some("reply"), Some("parent")),
        ("owner", 1, "matched", Some("old-reply"), Some("old-parent")),
        (
            "other",
            2,
            "matched",
            Some("other-reply"),
            Some("other-parent"),
        ),
        (
            "owner",
            1,
            "wrong-scope",
            Some("old-reply"),
            Some("old-parent"),
        ),
        (
            "other",
            2,
            "wrong-scope",
            Some("other-reply"),
            Some("other-parent"),
        ),
        ("owner", 2, "no-relations", None, None),
        ("owner", 2, "bad-parent", Some("reply"), Some("parent")),
        ("owner", 2, "bad-reply", Some("reply"), Some("parent")),
        ("owner", 2, "settlement", Some("reply"), Some("parent")),
        ("owner", 2, "member-only", Some("reply"), Some("parent")),
    ] {
        let header =
            canonical_command_digest(&(id, parent, &TaskStatus::Completed, &content, &projection))?;
        tx.execute(
            "INSERT INTO task_query_task_members(
                agent_id,identity_incarnation,task_id,content_digest,projection_digest,
                reply_message_id,created_at,parent_turn_id,task_status,header_digest)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,'completed',?9)",
            params![owner, inc, id, content, projection, reply, AT, parent, header],
        )?;
    }
    tx.execute_batch(
        "UPDATE task_query_task_members SET parent_turn_id='not-sealed' WHERE task_id='bad-parent';
         UPDATE task_query_task_members SET reply_message_id=x'ff' WHERE task_id='bad-reply';",
    )?;
    tx.commit()?;

    upgrade(&mut db)?;
    db.execute_batch("DROP TABLE task_query_task_members")?;
    for (id, reply, parent) in [
        ("matched", Some("reply"), Some("parent")),
        ("wrong-scope", None, None),
        ("missing", None, None),
        ("no-relations", None, None),
        ("bad-parent", Some("reply"), None),
        ("bad-reply", None, Some("parent")),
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
    assert_eq!(
        db.query_row("SELECT COUNT(*) FROM task_prune_tombstones", [], |r| {
            r.get::<_, i64>(0)
        })?,
        7
    );
    assert_eq!(audit(&db)?["incomplete_task_relation_prunes"], 4);
    for column in ["reply_message_id", "parent_turn_id"] {
        assert!(db
            .execute(
                &format!(
                    "UPDATE task_prune_tombstones SET {column}='forbidden'
                     WHERE family='result_settlement'"
                ),
                [],
            )
            .is_err());
    }
    Ok(())
}

#[test]
fn v131_keeps_unqualified_prune_if_legacy_task_members_table_is_missing() -> Result<()> {
    let mut db = v130()?;
    let tx = db.transaction()?;
    alias(&tx, ("owner", 2), Family::Task, "missing", 23, None)?;
    tx.execute_batch("DROP TABLE task_query_task_members")?;
    tx.commit()?;

    upgrade(&mut db)?;
    assert_eq!(current_schema_version(&db)?, 131);
    assert!(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM task_prune_tombstones
         WHERE agent_id='owner' AND identity_incarnation=2 AND family='task'
           AND record_id='missing' AND prune_revision=23
           AND reply_message_id IS NULL AND parent_turn_id IS NULL)",
        [],
        |r| r.get::<_, bool>(0),
    )?);
    assert_eq!(audit(&db)?["incomplete_task_relation_prunes"], 1);
    Ok(())
}

#[test]
fn v131_preserves_minimal_scoped_task_output_message_prunes() -> Result<()> {
    let mut db = v130()?;
    db.execute_batch(
        "INSERT INTO input_evidence_prune_tombstones VALUES
           ('owner',2,'message','overlap',9),
           ('owner',2,'message','missing-header',5),
           ('owner',2,'message','window-only',4),
           ('owner',3,'message','overlap',7);
         INSERT INTO task_message_order_headers VALUES
           ('owner',2,'overlap','permanent-head',50,'permanent-time',8,printf('%064d',0)),
           ('owner',2,'window-only','non-task-head',NULL,'window-time',3,printf('%064d',0)),
           ('owner',2,'fixed-only','different-version',90,'later-time',2,printf('%064d',2)),
           ('owner',3,'overlap','next-incarnation',51,'next-time',6,printf('%064d',0));
         INSERT INTO task_message_sources VALUES
           ('owner',2,'overlap','permanent-task',1,'completed','{}'),
           ('owner',2,'missing-header','unknown-order-task',0,'cancelled','{}'),
           ('owner',2,'fixed-only','different-task',0,'running','{}'),
           ('owner',2,'missing-fixed','known-fixed-task',1,'failed',
             json_object('revision',1,'content_digest',printf('%064d',1)));
         INSERT INTO task_query_fixed_manifests
           (inventory_id,agent_id,task_observed,message_observed,result_observed)
           VALUES ('fixed','owner',1,1,1),('unbound','owner',1,1,1);
         INSERT INTO task_query_fixed_messages (
           inventory_id,evidence_id,message_id,message_seq,created_at,source_task_id,
           is_result,message_status,content_digest,fingerprint_json)
           VALUES
           ('fixed','overlap','obsolete-head',30,'obsolete-time','obsolete-task',0,'running',printf('%064d',1),'{}'),
           ('fixed','fixed-only','fixed-head',40,'fixed-time','fixed-task',1,'interrupted',printf('%064d',1),'{}');
         UPDATE task_query_fixed_manifests SET sealed=1;
         INSERT INTO task_message_source_inventory VALUES ('owner',2,'fixed','seed','fixed');
         INSERT INTO task_output_fixed_input_prunes VALUES
           ('fixed','message','overlap','{}',printf('%064d',1)),
           ('fixed','message','fixed-only','{}',printf('%064d',1)),
           ('fixed','message','missing-fixed','{}',printf('%064d',1)),
           ('unbound','message','unbound-record','{}',printf('%064d',1)),
           ('fixed','brief','ignored-brief','{}',NULL);",
    )?;
    upgrade(&mut db)?;
    let columns = db
        .prepare("SELECT name FROM pragma_table_info('task_output_message_prune_tombstones')")?
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    assert_eq!(
        columns,
        [
            "agent_id",
            "identity_incarnation",
            "record_id",
            "prune_revision",
            "message_id",
            "message_seq",
            "created_at",
            "task_id",
            "is_result",
            "message_status",
        ]
    );
    let rows = db
        .prepare(
            "SELECT json_array(identity_incarnation,record_id,prune_revision,message_id,
                     message_seq,created_at,task_id,is_result,message_status)
             FROM task_output_message_prune_tombstones WHERE agent_id='owner'
             ORDER BY identity_incarnation,record_id",
        )?
        .query_map([], |r| r.get::<_, String>(0))?
        .map(|r| -> Result<Value> { Ok(serde_json::from_str(&r?)?) })
        .collect::<Result<Vec<_>>>()?;
    assert_eq!(
        rows,
        vec![
            json!([
                2,
                "fixed-only",
                1,
                "fixed-head",
                40,
                "fixed-time",
                "fixed-task",
                1,
                "interrupted"
            ]),
            json!([
                2,
                "missing-fixed",
                1,
                null,
                null,
                null,
                "known-fixed-task",
                1,
                "failed"
            ]),
            json!([
                2,
                "missing-header",
                5,
                null,
                null,
                null,
                "unknown-order-task",
                0,
                "cancelled"
            ]),
            json!([
                2,
                "overlap",
                9,
                "permanent-head",
                50,
                "permanent-time",
                "permanent-task",
                1,
                "completed"
            ]),
            json!([
                2,
                "window-only",
                4,
                "non-task-head",
                null,
                "window-time",
                null,
                null,
                null
            ]),
            json!([
                3,
                "overlap",
                7,
                "next-incarnation",
                51,
                "next-time",
                null,
                null,
                null
            ]),
        ],
    );
    let audit = audit(&db)?;
    assert_eq!(audit["permanent_message_prunes"], 4);
    assert_eq!(audit["fixed_message_prunes"], 2);
    assert_eq!(audit["incomplete_message_prunes"], 2);
    assert_eq!(audit["unbound_fixed_message_prunes"], 1);
    Ok(())
}

#[test]
fn v131_uses_only_bound_scoped_aliases_and_negative_evidence_wins() -> Result<()> {
    let mut db = v130()?;
    let tx = db.transaction()?;
    for (agent, inc) in [("owner", 2), ("unbound", 5)] {
        identity(&tx, agent, inc)?;
    }
    for inc in [1, 2] {
        tx.execute(
            "INSERT INTO agent_episode_continuity VALUES('owner',?1,1,'fresh_empty',NULL,?2)",
            params![inc, AT],
        )?;
    }
    for (owner, inc, id) in [
        ("owner", 2, "native"),
        ("owner", 1, "stale"),
        ("owner", 2, "pruned"),
        ("unbound", 5, "unbound"),
        ("owner", 2, "wrong-body"),
    ] {
        let pair = task(&tx, owner, id)?;
        alias(&tx, (owner, inc), Family::Task, id, 11, Some(&pair))?;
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
    alias(
        &tx,
        ("unbound", 5),
        Family::Result,
        "deleted-result",
        23,
        None,
    )?;
    task(&tx, "owner", "unproved")?;
    tx.execute(
        "UPDATE tasks SET summary='changed' WHERE task_id='wrong-body'",
        [],
    )?;
    tx.commit()?;

    upgrade(&mut db)?;
    assert_eq!(current_schema_version(&db)?, 131);
    assert_eq!(ownership(&db, Family::Task, "native")?, (Some(2), Some(11)));
    assert_eq!(
        ownership(&db, Family::Result, "settlement")?,
        (Some(2), Some(13))
    );
    for id in ["stale", "pruned", "unbound", "unproved", "wrong-body"] {
        assert_eq!(ownership(&db, Family::Task, id)?, (None, None), "{id}");
    }
    for (agent, inc, family, id, revision) in [
        ("owner", 1, "task", "pruned", 21),
        ("unbound", 5, "result_settlement", "deleted-result", 23),
    ] {
        let actual: i64 = db.query_row(
            "SELECT prune_revision FROM task_prune_tombstones
             WHERE agent_id=?1 AND identity_incarnation=?2 AND family=?3 AND record_id=?4",
            params![agent, inc, family, id],
            |r| r.get(0),
        )?;
        assert_eq!(actual, revision);
    }
    assert_eq!(audit(&db)?["skipped_records"], 1);
    for (table, key, id) in [
        ("tasks", "task_id", "native"),
        ("task_result_settlements", "result_identity", "settlement"),
    ] {
        for change in [
            "identity_incarnation=NULL",
            "task_publication_revision=NULL",
            "identity_incarnation=0",
            "task_publication_revision=1.5",
        ] {
            assert!(db
                .execute(&format!("UPDATE {table} SET {change} WHERE {key}=?1"), [id])
                .is_err());
        }
    }
    Ok(())
}

#[test]
fn v131_uses_legacy_result_projection_without_command_creation_column() -> Result<()> {
    let mut db = v130()?;
    let tx = db.transaction()?;
    identity(&tx, "owner", 2)?;
    tx.execute(
        "INSERT INTO agent_episode_continuity VALUES('owner',2,1,'fresh_empty',NULL,?1)",
        [AT],
    )?;
    // Seal a ParentTurn proof with the column present; it must still match
    // when v131 opens a legacy lineage that has not installed the column.
    let pair = settlement(&tx, "owner", "settlement")?;
    alias(
        &tx,
        ("owner", 2),
        Family::Result,
        "settlement",
        13,
        Some(&pair),
    )?;
    tx.commit()?;
    db.execute_batch("ALTER TABLE task_result_settlements DROP COLUMN command_creation_id")?;

    upgrade(&mut db)?;

    assert_eq!(current_schema_version(&db)?, 131);
    assert_eq!(
        ownership(&db, Family::Result, "settlement")?,
        (Some(2), Some(13))
    );
    assert_eq!(audit(&db)?["skipped_records"], 0);
    Ok(())
}

#[test]
fn v131_keeps_valid_births_only_for_owned_tasks_and_preserves_cursor_floors() -> Result<()> {
    let mut db = v130()?;
    let tx = db.transaction()?;
    for (agent, incarnation) in [("owner", 2), ("damaged", 3)] {
        identity(&tx, agent, incarnation)?;
        tx.execute(
            "INSERT INTO agent_episode_continuity VALUES(?1,?2,1,'fresh_empty',NULL,?3)",
            params![agent, incarnation, AT],
        )?;
    }
    for (agent, incarnation, id) in [
        ("owner", 2, "native"),
        ("owner", 2, "fixed-zero"),
        ("owner", 2, "wrong-scope"),
        ("owner", 2, "bad-birth"),
        ("owner", 2, "past-floor"),
        ("owner", 2, "negative"),
        ("damaged", 3, "bad-cursor"),
    ] {
        let pair = task(&tx, agent, id)?;
        alias(&tx, (agent, incarnation), Family::Task, id, 11, Some(&pair))?;
    }
    task(&tx, "owner", "unproved")?;
    tx.execute_batch(
        "INSERT INTO task_query_birth_cursors VALUES
           ('owner',1,27),('owner',2,100),('damaged',3,20.5),('gone:agent',3,52),('empty',1,0);
         INSERT INTO runtime_sequences VALUES('task_birth','3:gone:agent',60);
         INSERT INTO task_query_task_births VALUES
           ('owner',2,'native',7),('owner',2,'fixed-zero',0),('owner',1,'wrong-scope',1),
           ('owner',2,'unproved',9),('owner',2,'removed',100),
           ('owner',2,'bad-birth',3.5),('owner',2,'past-floor',101),
           ('damaged',3,'bad-cursor',1);
         PRAGMA ignore_check_constraints=ON;
         INSERT INTO task_query_task_births VALUES('owner',2,'negative',-1);
         PRAGMA ignore_check_constraints=OFF;",
    )?;
    tx.commit()?;

    upgrade(&mut db)?;
    for (id, incarnation, birth) in [
        ("native", Some(2), Some(7)),
        ("fixed-zero", Some(2), None),
        ("wrong-scope", Some(2), None),
        ("bad-birth", Some(2), None),
        ("past-floor", Some(2), None),
        ("negative", Some(2), None),
        ("bad-cursor", Some(3), None),
        ("unproved", None, None),
    ] {
        let actual: (Option<i64>, Option<i64>) = db.query_row(
            "SELECT identity_incarnation,task_birth_seq FROM tasks WHERE task_id=?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        assert_eq!(actual, (incarnation, birth), "{id}");
    }
    let mut query = db.prepare(
        "SELECT scope_key,last_value FROM runtime_sequences WHERE domain='task_birth' ORDER BY scope_key",
    )?;
    let floors: Vec<(String, i64)> = query
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    assert_eq!(
        floors,
        [
            ("1:empty".to_owned(), 0),
            ("1:owner".to_owned(), 27),
            ("2:owner".to_owned(), 100),
            ("3:gone:agent".to_owned(), 60),
        ]
    );
    let audit = audit(&db)?;
    assert_eq!(audit["preserved_births"], 1);
    assert_eq!(audit["skipped_births"], 4);
    assert_eq!(audit["skipped_birth_cursors"], 1);
    for invalid in ["0", "-1", "1.5", "'invalid'"] {
        assert!(db
            .execute(
                &format!("UPDATE tasks SET task_birth_seq={invalid} WHERE task_id='native'"),
                [],
            )
            .is_err());
    }
    assert!(db
        .execute(
            "UPDATE tasks SET task_birth_seq=1 WHERE task_id='unproved'",
            []
        )
        .is_err());
    assert!(db
        .execute(
            "UPDATE tasks SET identity_incarnation=NULL,task_publication_revision=NULL WHERE task_id='native'",
            [],
        )
        .is_err());
    Ok(())
}

#[derive(Clone, Copy)]
enum SeedCase {
    Healthy,
    VerifiedTranscriptPrunes,
    MissingCheckpoint,
    BadCaptureDigest,
    MissingManifest,
    UnsealedManifest,
    InventoryCountDrift,
    InventoryDigestDrift,
}

fn fixed_seed(tx: &Transaction<'_>, agent: &str, case: SeedCase) -> Result<()> {
    fixed_seed_with_message_observation(tx, agent, case, true)
}

fn fixed_seed_with_message_observation(
    tx: &Transaction<'_>,
    agent: &str,
    case: SeedCase,
    message_observed: bool,
) -> Result<()> {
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
    let transcript_members = if matches!(case, SeedCase::VerifiedTranscriptPrunes) {
        ["canonical", "fixed-only", "mismatched", "stale"]
            .into_iter()
            .map(|id| {
                let turn = format!("turn-{id}");
                let fingerprint = json!({"related_turn_id": turn}).to_string();
                let encoded = serde_json::to_vec(&json!(["transcript", id, turn, fingerprint]))?;
                hash.update(u64::try_from(encoded.len())?.to_le_bytes());
                hash.update(&encoded);
                Ok((id, turn, fingerprint))
            })
            .collect::<Result<Vec<_>>>()?
    } else {
        Vec::new()
    };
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
        message_table_observed: message_observed,
        result_table_observed: true,
        metadata_digest: format!("{:x}", hash.finalize()),
    };
    if !matches!(case, SeedCase::MissingManifest) {
        tx.execute(
            "INSERT INTO task_query_fixed_manifests
             (inventory_id,agent_id,task_count,task_observed,message_observed,result_observed,metadata_digest)
             VALUES(?1,?2,?3,1,?4,1,?5)",
            params![inventory.id, agent, inventory.task_count, message_observed, inventory.metadata_digest],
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
        for (id, turn, fingerprint) in transcript_members {
            tx.execute(
                "INSERT INTO task_query_fixed_input_members
                   (inventory_id,family,record_id,related_turn_id,fingerprint_json)
                 VALUES(?1,'transcript',?2,?3,?4)",
                params![inventory.id, id, turn, fingerprint],
            )?;
            tx.execute(
                "INSERT INTO task_output_fixed_input_prunes
                   (inventory_id,family,record_id,fingerprint_json)
                 VALUES(?1,'transcript',?2,?3)",
                params![
                    inventory.id,
                    id,
                    if id == "mismatched" {
                        "{}"
                    } else {
                        &fingerprint
                    }
                ],
            )?;
        }
        if !matches!(case, SeedCase::UnsealedManifest) {
            tx.execute(
                "UPDATE task_query_fixed_manifests SET sealed=1 WHERE inventory_id=?1",
                [&inventory.id],
            )?;
        }
    }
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
fn v131_preserves_only_verified_canonical_transcript_prune_relations() -> Result<()> {
    let mut db = v130()?;
    let tx = db.transaction()?;
    fixed_seed(&tx, "owner", SeedCase::VerifiedTranscriptPrunes)?;
    tx.execute_batch(
        "INSERT INTO input_evidence_prune_tombstones
           (agent_id,identity_incarnation,family,record_id,prune_revision)
         VALUES ('owner',3,'transcript','canonical',2),
                ('owner',3,'transcript','mismatched',2),
                ('owner',3,'transcript','stale',4),
                ('owner',3,'transcript','scoped',4),
                ('owner',3,'transcript','erased',4),
                ('owner',4,'transcript','canonical',2);
         INSERT INTO task_output_current_input_relations
           (agent_id,identity_incarnation,family,record_id,revision,related_turn_id)
         VALUES ('owner',3,'transcript','scoped',3,'turn-scoped'),
                ('owner',3,'transcript','erased',3,'turn-erased'),
                ('owner',3,'transcript','stale',2,'turn-wrong-revision'),
                ('other',4,'transcript','canonical',1,'turn-foreign');",
    )?;
    tx.execute(
        "INSERT INTO turn_records
           (agent_id,turn_id,turn_index,created_at,payload_json,content_deleted_at)
         VALUES ('owner','turn-erased',1,?1,'{}',?1)",
        [AT],
    )?;
    tx.commit()?;
    upgrade(&mut db)?;

    let rows = db
        .prepare(
            "SELECT identity_incarnation,record_id,related_turn_id
             FROM input_evidence_prune_tombstones WHERE family='transcript'
             ORDER BY identity_incarnation,record_id",
        )?
        .query_map([], |r| {
            Ok((
                r.get::<_, u64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    assert_eq!(
        rows,
        [
            (3, "canonical".into(), Some("turn-canonical".into())),
            (3, "erased".into(), None),
            (3, "mismatched".into(), None),
            (3, "scoped".into(), Some("turn-scoped".into())),
            (3, "stale".into(), None),
            (4, "canonical".into(), None),
        ]
    );
    assert_eq!(audit(&db)?["transcript_prune_relations"], 2);
    assert_eq!(audit(&db)?["incomplete_transcript_prune_relations"], 4);
    assert!(db
        .execute(
            "INSERT INTO input_evidence_prune_tombstones
             VALUES ('owner',3,'message','not-a-transcript',2,'turn-scoped')",
            [],
        )
        .is_err());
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
fn v131_backfills_only_verified_current_generation_sealed_source_gaps() -> Result<()> {
    let mut db = v130()?;
    let tx = db.transaction()?;
    for (agent, case, observed) in [
        ("bad-capture", SeedCase::BadCaptureDigest, false),
        ("count-drift", SeedCase::InventoryCountDrift, false),
        ("digest-drift", SeedCase::InventoryDigestDrift, false),
        ("missing-binding", SeedCase::Healthy, false),
        ("missing-checkpoint", SeedCase::MissingCheckpoint, false),
        ("missing-manifest", SeedCase::MissingManifest, false),
        ("observed-empty", SeedCase::Healthy, true),
        ("stale-generation", SeedCase::Healthy, false),
        ("unsealed", SeedCase::UnsealedManifest, false),
        ("wrong-inventory", SeedCase::Healthy, false),
        ("wrong-seed", SeedCase::Healthy, false),
        ("z-verified-gap", SeedCase::Healthy, false),
    ] {
        fixed_seed_with_message_observation(&tx, agent, case, observed)?;
        tx.execute(
            "INSERT INTO task_message_source_inventory
               (agent_id,identity_incarnation,origin,seed_id,query_inventory_id)
             VALUES (?1,3,'fixed',?2,?3)",
            params![agent, format!("seed-{agent}"), format!("inventory-{agent}")],
        )?;
    }
    tx.execute_batch(
        "DELETE FROM agent_episode_continuity WHERE agent_id='missing-binding';
         UPDATE agent_identities SET payload_json=json_set(payload_json,'$.incarnation',4)
           WHERE agent_id='stale-generation';
         UPDATE task_message_source_inventory SET query_inventory_id='inventory-z-verified-gap'
           WHERE agent_id='wrong-inventory';
         UPDATE task_message_source_inventory SET seed_id='seed-z-verified-gap'
           WHERE agent_id='wrong-seed';",
    )?;
    fixed_seed_with_message_observation(&tx, "no-fixed-source", SeedCase::Healthy, false)?;
    tx.commit()?;

    upgrade(&mut db)?;
    let mut query = db.prepare(
        "SELECT agent_id,identity_incarnation,family,reason FROM task_output_source_gaps",
    )?;
    let evidence = query
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    assert_eq!(
        evidence,
        [(
            "z-verified-gap".to_owned(),
            3,
            "message".to_owned(),
            "sealed_unobserved".to_owned()
        )]
    );
    assert_eq!(audit(&db)?["source_gap_tombstones"], 1);
    assert_eq!(audit(&db)?["skipped_source_gap_scopes"], 9);
    Ok(())
}

#[test]
fn v131_does_not_swallow_sqlite_failures() -> Result<()> {
    let mut db = v130()?;
    let tx = db.transaction()?;
    fixed_seed(&tx, "healthy", SeedCase::Healthy)?;
    tx.commit()?;
    db.execute("DROP TABLE task_domain_seed_recovery_current", [])?;
    let error = upgrade(&mut db).unwrap_err();
    assert!(matches!(
        error.downcast_ref::<rusqlite::Error>(),
        Some(rusqlite::Error::SqliteFailure(..))
    ));
    assert_eq!(current_schema_version(&db)?, 130);
    let schema_applied: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name='task_prune_tombstones')",
        [],
        |r| r.get(0),
    )?;
    assert!(!schema_applied);
    Ok(())
}

#[test]
fn v131_rolls_back_birth_cursor_migration_on_sqlite_write_failure() -> Result<()> {
    let mut db = v130()?;
    db.execute_batch(
        "INSERT INTO task_query_birth_cursors VALUES('owner',2,7);
         CREATE TRIGGER reject_task_birth_floor BEFORE INSERT ON runtime_sequences
         WHEN NEW.domain='task_birth'
         BEGIN SELECT RAISE(ABORT, 'task birth sequence write failed'); END;",
    )?;
    let error = upgrade(&mut db).unwrap_err();
    assert!(matches!(
        error.downcast_ref::<rusqlite::Error>(),
        Some(rusqlite::Error::SqliteFailure(..))
    ));
    assert_eq!(current_schema_version(&db)?, 130);
    assert!(db.prepare("SELECT task_birth_seq FROM tasks").is_err());
    Ok(())
}
