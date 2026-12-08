//! v125 and pre-v125 historical upgrade readers of retired Work qualification evidence.
use super::*;
use crate::runtime_db::episode_snapshot::work_checkpoint;

pub(in crate::runtime_db) fn capture_work_domain_upgrade_tx(tx: &Transaction<'_>) -> Result<()> {
    let mut statement =
        tx.prepare("SELECT seed_id,source_kind FROM episode_continuity_seeds ORDER BY seed_id")?;
    let rows = statement
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    for (seed, kind) in rows {
        capture_work_domain_seed_tx(
            tx,
            &seed,
            if kind.starts_with("upgrade_") {
                "upgrade"
            } else {
                "legacy_import"
            },
        )?;
        let imported: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM episode_continuity_imports WHERE seed_id=?1)",
            [&seed],
            |row| row.get(0),
        )?;
        if imported {
            capture_work_domain_seed_tx(tx, &seed, "first_import")?;
        }
    }
    Ok(())
}

pub(super) fn capture_work_domain_seed_tx(
    tx: &Transaction<'_>,
    seed: &str,
    phase: &str,
) -> Result<()> {
    let checkpoint = work_checkpoint::load(tx, seed, phase)?;
    let json = serde_json::to_vec(&checkpoint)?;
    observe_metadata(checkpoint.record_digests.len(), json.len())?;
    let previous: Option<String> = tx
        .query_row(
            "SELECT metadata_digest FROM work_domain_captures WHERE seed_id=?1 AND capture_phase=?2",
            params![seed, phase],
            |row| row.get(0),
        )
        .optional()?;
    let expected = digest(&json);
    if let Some(previous) = previous {
        ensure!(previous == expected, "fixed Work manifest was replaced");
        return Ok(());
    }
    tx.execute(
        "INSERT INTO work_domain_captures(seed_id,capture_phase,metadata_digest) VALUES(?1,?2,?3)",
        params![seed, phase, expected],
    )?;
    for (typed, digest) in &checkpoint.record_digests {
        let key = checkpoint_key(typed)?;
        tx.execute(
            "INSERT INTO work_domain_eligibility(seed_id,capture_phase,family,record_id,content_digest) VALUES(?1,?2,?3,?4,?5)",
            params![seed, phase, family_name(key.family), key.id, digest],
        )?;
    }
    Ok(())
}

pub(super) fn checkpoint_key(value: &str) -> Result<WorkKey> {
    let (family, id) = value.split_once(':').context("invalid fixed Work key")?;
    ensure!(!id.is_empty(), "empty fixed Work ID");
    Ok(WorkKey::new(
        match family {
            "work_item" => WorkFamily::Work,
            "wait" => WorkFamily::Wait,
            "continuation" => WorkFamily::Frame,
            _ => anyhow::bail!("invalid fixed Work family"),
        },
        id,
    ))
}

const FAMILIES: [WorkFamily; 3] = [WorkFamily::Work, WorkFamily::Wait, WorkFamily::Frame];

#[derive(Default)]
struct Evidence {
    present: BTreeMap<(String, i64), i64>,
    pending_binding_or_seal: bool,
    unverified_member: bool,
    wrong_owner: bool,
    pruned: bool,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
enum Reason {
    Backfilled,
    NoEvidence,
    Conflict,
    OwnerMismatch,
    MissingBody,
    PrunedBody,
    PendingBindingOrSeal,
    UnverifiedMember,
}

type Audit = BTreeMap<(WorkFamily, Reason), usize>;

pub(in crate::runtime_db) fn backfill_canonical_work_ownership_tx(
    tx: &Transaction<'_>,
) -> Result<()> {
    let audit = backfill(tx)?;
    for ((family, reason), count) in audit {
        tracing::info!(
            schema_version = 125,
            family = family_name(family),
            ?reason,
            count,
            "canonical Work ownership upgrade"
        );
    }
    Ok(())
}

fn backfill(tx: &Transaction<'_>) -> Result<Audit> {
    let mut keys = BTreeMap::<WorkKey, Evidence>::new();
    let mut audit = Audit::new();
    let mut aliases = tx.prepare(
        "SELECT family,record_id,agent_id,identity_incarnation,revision,availability
         FROM work_domain_records WHERE availability IN ('present','pruned')",
    )?;
    let mut rows = aliases.query([])?;
    while let Some(row) = rows.next()? {
        let family = parse_family(&row.get::<_, String>(0)?)?;
        let evidence = keys
            .entry(WorkKey::new(family, row.get::<_, String>(1)?))
            .or_default();
        if row.get::<_, String>(5)? == "pruned" {
            evidence.pruned = true;
        } else {
            evidence
                .present
                .insert((row.get(2)?, row.get(3)?), row.get(4)?);
        }
    }
    backfill_fixed_seeds(tx, &mut keys)?;

    for family in FAMILIES {
        let (table, id) = family_table(family);
        let mut read = tx.prepare(&format!("SELECT {id},agent_id FROM {table} ORDER BY {id}"))?;
        let mut update = tx.prepare(&format!(
            "UPDATE {table}
             SET identity_incarnation=?3,work_publication_revision=?4
             WHERE {id}=?1 AND agent_id=?2 AND identity_incarnation IS NULL"
        ))?;
        let mut rows = read.query([])?;
        while let Some(row) = rows.next()? {
            let record_id: String = row.get(0)?;
            let agent: String = row.get(1)?;
            let mut evidence = keys
                .remove(&WorkKey::new(family, &record_id))
                .unwrap_or_default();
            let reason = if evidence.pruned {
                Reason::PrunedBody
            } else if evidence.wrong_owner
                || evidence.present.keys().any(|(owner, _)| owner != &agent)
            {
                Reason::OwnerMismatch
            } else if evidence.present.len() > 1 {
                Reason::Conflict
            } else if let Some(((_, incarnation), revision)) = evidence.present.pop_first() {
                ensure!(
                    incarnation > 0 && revision > 0,
                    "invalid historical Work address"
                );
                ensure!(
                    update.execute(params![record_id, agent, incarnation, revision])? == 1,
                    "canonical Work ownership changed during upgrade"
                );
                Reason::Backfilled
            } else if evidence.pending_binding_or_seal {
                Reason::PendingBindingOrSeal
            } else if evidence.unverified_member {
                Reason::UnverifiedMember
            } else {
                Reason::NoEvidence
            };
            *audit.entry((family, reason)).or_default() += 1;
        }
    }
    for (key, evidence) in keys {
        if !evidence.pruned || !evidence.present.is_empty() || evidence.unverified_member {
            *audit.entry((key.family, Reason::MissingBody)).or_default() += 1;
        }
    }
    Ok(audit)
}

fn parse_family(family: &str) -> Result<WorkFamily> {
    Ok(match family {
        "work" => WorkFamily::Work,
        "wait" => WorkFamily::Wait,
        "frame" => WorkFamily::Frame,
        _ => anyhow::bail!("invalid old Work family"),
    })
}

fn is_sqlite_fatal(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<rusqlite::Error>()
        .is_some_and(|err| !matches!(err, rusqlite::Error::FromSqlConversionFailure(..)))
}

fn mark_seed_eligibility_unverified(
    tx: &Transaction<'_>,
    seed: &str,
    keys: &mut BTreeMap<WorkKey, Evidence>,
) -> Result<()> {
    let mut query = tx.prepare(
        "SELECT DISTINCT family, record_id FROM work_domain_eligibility WHERE seed_id=?1",
    )?;
    let mut rows = query.query([seed])?;
    while let Some(row) = rows.next()? {
        let family: String = row.get(0)?;
        let record_id: String = row.get(1)?;
        if let Ok(family) = parse_family(&family) {
            keys.entry(WorkKey::new(family, record_id))
                .or_default()
                .unverified_member = true;
        }
    }
    Ok(())
}

fn backfill_fixed_seeds(
    tx: &Transaction<'_>,
    keys: &mut BTreeMap<WorkKey, Evidence>,
) -> Result<()> {
    let mut seeds = tx.prepare(
        "SELECT s.seed_id,s.agent_id,s.identity_incarnation,b.agent_id,b.identity_incarnation,
                s.import_required AND i.seed_id IS NULL,
                b.mode IS NULL OR (b.mode='legacy_adopted' AND b.policy_version=s.policy_version)
         FROM episode_continuity_seeds s
         LEFT JOIN agent_episode_continuity b ON b.seed_id=s.seed_id
         LEFT JOIN episode_continuity_imports i ON i.seed_id=s.seed_id
         ORDER BY s.seed_id",
    )?;
    let mut rows = seeds.query([])?;
    while let Some(row) = rows.next()? {
        let seed: String = row.get(0)?;
        let agent: String = row.get(1)?;
        let seed_incarnation: Option<i64> = row.get(2)?;
        let binding_agent: Option<String> = row.get(3)?;
        let binding_incarnation: Option<i64> = row.get(4)?;
        let import_pending: bool = row.get(5)?;
        let mode_valid: bool = row.get(6)?;
        let binding_valid = mode_valid
            && binding_agent.as_ref().is_none_or(|bound| bound == &agent)
            && binding_incarnation
                .is_none_or(|bound| bound > 0 && seed_incarnation.is_none_or(|seed| seed == bound));
        let Some((effective, original)) = load_capture_members(tx, &seed, keys)? else {
            continue;
        };
        for (key, expected) in effective {
            let evidence = keys.entry(key.clone()).or_default();
            evidence.unverified_member = true;
            if evidence.pruned {
                continue;
            }
            let (table, id) = family_table(key.family);
            let owner: Option<String> = tx
                .query_row(
                    &format!("SELECT agent_id FROM {table} WHERE {id}=?1"),
                    [&key.id],
                    |r| r.get(0),
                )
                .optional()?;
            let Some(owner) = owner else { continue };
            if owner != agent || !binding_valid {
                evidence.wrong_owner = true;
                continue;
            }
            let stored = match stored_on(tx, &agent, &key) {
                Ok(Some(row)) => row,
                Ok(None) => continue,
                // Non-root body damage is not a reason to block every Agent
                // from upgrading. Required roots fail through their loader.
                Err(error) if !is_sqlite_fatal(&error) => continue,
                Err(error) => return Err(error),
            };
            if !matches_fixed_body(tx, &seed, &key, &stored, &expected, original.get(&key))? {
                continue;
            }
            if let Some(incarnation) = binding_incarnation.filter(|_| !import_pending) {
                evidence
                    .present
                    .entry((agent.clone(), incarnation))
                    .or_insert(1);
            } else {
                // Unbound or unsealed seeds are never dynamically claimed at
                // runtime (#4819); leave canonical identity_incarnation NULL.
                evidence.pending_binding_or_seal = true;
            }
        }
    }
    Ok(())
}

type VerifiedCaptureMembers = (BTreeMap<WorkKey, String>, BTreeMap<WorkKey, String>);

// Keep first_import precedence, but retain the original anchor to validate a
// cancellation already committed by the old exclusive startup writer.
// Per-seed historical metadata drift degrades to skipping that seed rather than
// aborting the whole database upgrade; canonical rows stay unowned (NULL).
fn load_capture_members(
    tx: &Transaction<'_>,
    seed: &str,
    keys: &mut BTreeMap<WorkKey, Evidence>,
) -> Result<Option<VerifiedCaptureMembers>> {
    let mut effective = BTreeMap::new();
    let mut original = BTreeMap::new();
    let mut captures = tx.prepare(
        "SELECT capture_phase,metadata_digest FROM work_domain_captures WHERE seed_id=?1
         ORDER BY CASE capture_phase WHEN 'first_import' THEN 1 ELSE 0 END",
    )?;
    let mut rows = captures.query([seed])?;
    while let Some(row) = rows.next()? {
        let phase: String = row.get(0)?;
        let expected: String = row.get(1)?;
        let checkpoint = match work_checkpoint::load(tx, seed, &phase) {
            Ok(checkpoint) => checkpoint,
            Err(error) if !is_sqlite_fatal(&error) => {
                tracing::warn!(
                    schema_version = 125,
                    seed_id = %seed,
                    capture_phase = %phase,
                    error = %format!("{error:#}"),
                    "skipping unverified historical Work seed capture: checkpoint load failed"
                );
                mark_seed_eligibility_unverified(tx, seed, keys)?;
                return Ok(None);
            }
            Err(error) => return Err(error),
        };
        let bytes = serde_json::to_vec(&checkpoint)?;
        observe_metadata(checkpoint.record_digests.len(), bytes.len())?;
        if digest(&bytes) != expected {
            tracing::warn!(
                schema_version = 125,
                seed_id = %seed,
                capture_phase = %phase,
                "skipping unverified historical Work seed capture: checkpoint metadata digest mismatch"
            );
            mark_seed_eligibility_unverified(tx, seed, keys)?;
            return Ok(None);
        }
        let count: usize = tx.query_row(
            "SELECT count(*) FROM work_domain_eligibility WHERE seed_id=?1 AND capture_phase=?2",
            params![seed, phase],
            |row| row.get(0),
        )?;
        if count != checkpoint.record_digests.len() {
            tracing::warn!(
                schema_version = 125,
                seed_id = %seed,
                capture_phase = %phase,
                eligibility_count = count,
                checkpoint_count = checkpoint.record_digests.len(),
                "skipping unverified historical Work seed capture: member count mismatch"
            );
            mark_seed_eligibility_unverified(tx, seed, keys)?;
            return Ok(None);
        }
        for (typed, expected) in checkpoint.record_digests {
            let key = match checkpoint_key(&typed) {
                Ok(key) => key,
                Err(error) => {
                    tracing::warn!(
                        schema_version = 125,
                        seed_id = %seed,
                        capture_phase = %phase,
                        typed_key = %typed,
                        error = %format!("{error:#}"),
                        "skipping unverified historical Work seed capture: invalid member key"
                    );
                    mark_seed_eligibility_unverified(tx, seed, keys)?;
                    return Ok(None);
                }
            };
            // The old blocker backfill could update the index digest without
            // changing the immutable checkpoint. Use the index for membership,
            // and prove the body against the checkpoint below.
            let indexed: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM work_domain_eligibility
                 WHERE seed_id=?1 AND capture_phase=?2 AND family=?3 AND record_id=?4)",
                params![seed, phase, family_name(key.family), key.id],
                |r| r.get(0),
            )?;
            if !indexed {
                tracing::warn!(
                    schema_version = 125,
                    seed_id = %seed,
                    capture_phase = %phase,
                    family = family_name(key.family),
                    record_id = %key.id,
                    "skipping unverified historical Work seed capture: missing eligibility member"
                );
                mark_seed_eligibility_unverified(tx, seed, keys)?;
                return Ok(None);
            }
            if phase != "first_import" {
                original.insert(key.clone(), expected.clone());
            }
            effective.insert(key, expected);
        }
    }
    Ok(Some((effective, original)))
}

fn matches_fixed_body(
    tx: &Transaction<'_>,
    seed: &str,
    key: &WorkKey,
    stored: &StoredRecord,
    expected: &str,
    original: Option<&String>,
) -> Result<bool> {
    if let CanonicalWorkRecord::Wait(wait) = &stored.record {
        let overlay: Option<(String, String)> = tx
            .query_row(
                "SELECT original_digest,content_digest FROM work_domain_seed_recovery_current
             WHERE seed_id=?1 AND family='wait' AND record_id=?2 AND revision>0",
                params![seed, key.id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if let Some((anchor, current)) = overlay {
            return Ok(wait.status == crate::types::WaitConditionStatus::Cancelled
                && original == Some(&anchor)
                && (expected == anchor || expected == current)
                && stored.digest() == current);
        }
    }
    if stored.digest() == expected {
        return Ok(true);
    }
    if let CanonicalWorkRecord::Work(work) = &stored.record {
        if let (Some(blocker), Some(wait_id)) = (
            work.blocked_by.as_deref(),
            work.blocked_by_wait_id.as_deref(),
        ) {
            let mut original = work.clone();
            original.blocked_by_wait_id = None;
            if digest(&serde_json::to_vec(&original)?) == expected {
                return Ok(holon_storage::migrations::historical_blocker_wait_id_tx(
                    tx,
                    &work.agent_id,
                    &work.id,
                    blocker,
                )?
                .as_deref()
                    == Some(wait_id));
            }
        }
    }
    Ok(false)
}

#[cfg(all(test, holon_lib_test_shard = "b"))]
mod tests {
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
}
