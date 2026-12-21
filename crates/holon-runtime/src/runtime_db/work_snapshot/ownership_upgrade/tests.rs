use super::*;
use rusqlite::Connection;

#[test]
fn ownership_upgrade_counts_each_family_without_guessing_a_generation() -> Result<()> {
    let mut connection = Connection::open_in_memory()?;
    connection.execute_batch(holon_storage::schema::EPISODE_CONTINUITY_SCHEMA)?;
    connection.execute_batch(holon_storage::schema::WORK_DOMAIN_SCHEMA)?;
    connection.execute_batch(
        "CREATE TABLE execution_protocol_attempts(agent_id TEXT, payload_json TEXT);",
    )?;
    connection.execute_batch(holon_storage::schema::INPUT_EVIDENCE_SCHEMA)?;
    let tx = connection.transaction()?;
    for family in FAMILIES {
        let (table, id) = family_table(family);
        tx.execute_batch(&format!(
            "CREATE TABLE {table}({id} TEXT PRIMARY KEY, agent_id TEXT, payload_json TEXT);
                 INSERT INTO {table} VALUES
                 ('positive','agent','{{}}'),('absent','agent','{{}}'),
                 ('ambiguous','agent','{{}}'),('wrong_owner','agent','{{}}'),
                 ('prune_wins','agent','{{}}');"
        ))?;
        tx.execute(
            "INSERT INTO work_domain_records VALUES
                 ('agent',3,?1,'positive',19,'present','digest','{}'),
                 ('agent',3,?1,'absent',20,'absent',NULL,NULL),
                 ('agent',3,?1,'ambiguous',21,'present','digest','{}'),
                 ('agent',5,?1,'ambiguous',22,'present','digest','{}'),
                 ('someone_else',3,?1,'wrong_owner',23,'present','digest','{}'),
                 ('agent',3,?1,'prune_wins',24,'pruned',NULL,NULL),
                 ('agent',9,?1,'prune_wins',25,'present','digest','{}'),
                 ('agent',3,?1,'missing',26,'present','digest','{}')",
            [family_name(family)],
        )?;
    }
    tx.execute_batch(holon_storage::schema::CANONICAL_WORK_OWNERSHIP_SCHEMA)?;
    let audit = backfill(&tx)?;
    for family in FAMILIES {
        for reason in [
            Reason::Backfilled,
            Reason::NoEvidence,
            Reason::Conflict,
            Reason::OwnerMismatch,
            Reason::MissingBody,
            Reason::PrunedBody,
        ] {
            assert_eq!(
                audit.get(&(family, reason)),
                Some(&1),
                "{family:?} {reason:?}"
            );
        }
        let (table, id) = family_table(family);
        let rows = tx
                .prepare(&format!(
                    "SELECT {id},identity_incarnation,work_publication_revision
                     FROM {table} WHERE identity_incarnation IS NOT NULL OR work_publication_revision IS NOT NULL"
                ))?
                .query_map([], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
        assert_eq!(rows, vec![("positive".to_owned(), 3, 19)]);
        assert_eq!(
                tx.query_row(
                    "SELECT prune_revision FROM work_prune_tombstones WHERE family=?1 AND record_id='prune_wins'",
                    [family_name(family)],
                    |r| r.get::<_, i64>(0),
                )?,
                24,
            );
    }
    assert_eq!(audit.len(), 18);
    Ok(())
}

#[test]
fn corrupt_historical_seed_capture_skips_backfill_without_blocking_upgrade() -> Result<()> {
    let mut connection = Connection::open_in_memory()?;
    connection.execute_batch(holon_storage::schema::EPISODE_CONTINUITY_SCHEMA)?;
    connection.execute_batch(holon_storage::schema::WORK_DOMAIN_SCHEMA)?;
    connection.execute_batch(
            "CREATE TABLE work_items(
                work_item_id TEXT PRIMARY KEY, agent_id TEXT NOT NULL, state TEXT NOT NULL,
                objective TEXT NOT NULL, revision INTEGER NOT NULL,
                created_at TEXT NOT NULL, updated_at TEXT NOT NULL, payload_json TEXT NOT NULL
             );
             CREATE TABLE wait_conditions(wait_condition_id TEXT PRIMARY KEY, agent_id TEXT NOT NULL, payload_json TEXT NOT NULL);
             CREATE TABLE work_item_continuations(continuation_id TEXT PRIMARY KEY, agent_id TEXT NOT NULL, payload_json TEXT NOT NULL);",
        )?;
    let tx = connection.transaction()?;
    for (agent, work_id) in [
        ("healthy", "w-healthy"),
        ("bad-digest", "w-bad-digest"),
        ("missing-ckpt", "w-missing-ckpt"),
        ("bad-count", "w-bad-count"),
    ] {
        let mut item = crate::types::WorkItemRecord::new(
            agent,
            format!("work for {agent}"),
            crate::types::WorkItemState::Open,
        );
        item.id = work_id.to_owned();
        let payload = serde_json::to_string(&item)?;
        tx.execute(
                "INSERT INTO work_items
                   (work_item_id,agent_id,state,objective,revision,created_at,updated_at,payload_json)
                 VALUES (?1,?2,'open',?3,?4,?5,?6,?7)",
                params![
                    item.id,
                    item.agent_id,
                    item.objective,
                    item.revision,
                    item.created_at.to_rfc3339(),
                    item.updated_at.to_rfc3339(),
                    payload,
                ],
            )?;
        let body_digest = digest(payload.as_bytes());
        let mut checkpoint =
            crate::runtime_db::episode_snapshot::work_checkpoint::WorkContinuityCheckpoint {
                policy_version: 1,
                result_table_observed: false,
                nonopen: Some(
                    crate::runtime_db::episode_snapshot::work_checkpoint::WorkLegacyWindow {
                        work_item_ids: Vec::new(),
                        is_exhaustive: true,
                    },
                ),
                record_digests: BTreeMap::from([(
                    format!("work_item:{work_id}"),
                    body_digest.clone(),
                )]),
                unavailable_refs: BTreeSet::new(),
                latest_results: BTreeMap::new(),
                completion_sources: BTreeMap::new(),
                turn_wait_keys: BTreeMap::new(),
                task_wait_keys: BTreeMap::new(),
                trigger_wait_keys: BTreeMap::new(),
            };
        let ckpt_digest = digest(&serde_json::to_vec(&checkpoint)?);
        let roots_json = if agent == "missing-ckpt" {
            serde_json::to_string(&serde_json::json!({
                "work_item_ids": [],
                "source_refs": [],
                "record_digests": {},
                "unavailable_refs": [],
            }))?
        } else {
            if agent == "bad-count" {
                checkpoint
                    .record_digests
                    .insert("work_item:phantom".into(), "deadbeef".into());
            }
            serde_json::to_string(&serde_json::json!({
                "work_item_ids": [],
                "source_refs": [],
                "record_digests": {},
                "unavailable_refs": [],
                "work_domain_checkpoint": checkpoint,
            }))?
        };
        let capture_digest = match agent {
            "bad-digest" => "tampered-digest".to_owned(),
            "bad-count" => digest(&serde_json::to_vec(&checkpoint)?),
            _ => ckpt_digest,
        };
        let seed_id = format!("seed-{agent}");
        tx.execute(
            "INSERT INTO episode_continuity_seeds
                   (seed_id,agent_id,policy_version,boundary_id,identity_incarnation,source_kind,
                    roots_json,candidate_payloads_json,import_required,captured_at)
                 VALUES (?1,?2,1,'boundary',1,'upgrade_identity',?3,'[]',0,'2026-01-01T00:00:00Z')",
            params![seed_id, agent, roots_json],
        )?;
        tx.execute(
            "INSERT INTO agent_episode_continuity
                   (agent_id,identity_incarnation,policy_version,mode,seed_id,bound_at)
                 VALUES (?1,1,1,'legacy_adopted',?2,'2026-01-01T00:00:00Z')",
            params![agent, seed_id],
        )?;
        tx.execute(
            "INSERT INTO work_domain_captures(seed_id,capture_phase,metadata_digest)
                 VALUES (?1,'upgrade',?2)",
            params![seed_id, capture_digest],
        )?;
        tx.execute(
                "INSERT INTO work_domain_eligibility(seed_id,capture_phase,family,record_id,content_digest)
                 VALUES (?1,'upgrade','work',?2,?3)",
                params![seed_id, work_id, body_digest],
            )?;
    }
    tx.execute_batch(holon_storage::schema::CANONICAL_WORK_OWNERSHIP_SCHEMA)?;
    let audit = backfill(&tx)?;
    assert_eq!(audit.get(&(WorkFamily::Work, Reason::Backfilled)), Some(&1));
    assert_eq!(
        audit.get(&(WorkFamily::Work, Reason::UnverifiedMember)),
        Some(&3)
    );
    let backfilled: Vec<(String, Option<i64>, Option<i64>)> = tx
        .prepare(
            "SELECT work_item_id, identity_incarnation, work_publication_revision
                 FROM work_items ORDER BY work_item_id",
        )?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    assert_eq!(
        backfilled,
        vec![
            ("w-bad-count".into(), None, None),
            ("w-bad-digest".into(), None, None),
            ("w-healthy".into(), Some(1), Some(1)),
            ("w-missing-ckpt".into(), None, None),
        ]
    );
    Ok(())
}
