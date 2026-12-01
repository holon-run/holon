//! v125 is the only new reader of retired Work qualification evidence.
use super::{qualification::checkpoint_key, *};
use crate::runtime_db::episode_snapshot::work_checkpoint;

const FAMILIES: [WorkFamily; 3] = [WorkFamily::Work, WorkFamily::Wait, WorkFamily::Frame];

#[derive(Default)]
struct Evidence {
    present: BTreeMap<(String, i64), i64>,
    pending: Option<String>,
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
             SET identity_incarnation=?3,work_publication_revision=?4,work_pending_seed_id=?5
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
                    update.execute(params![
                        record_id,
                        agent,
                        incarnation,
                        revision,
                        None::<String>
                    ])? == 1,
                    "canonical Work ownership changed during upgrade"
                );
                Reason::Backfilled
            } else if let Some(seed) = evidence.pending {
                ensure!(
                    update.execute(params![record_id, agent, None::<i64>, None::<i64>, seed])? == 1,
                    "pending Work owner changed during upgrade"
                );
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
        let (effective, original) = copy_capture_members(tx, &seed)?;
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
                Err(error)
                    if error.downcast_ref::<rusqlite::Error>().is_none_or(|err| {
                        matches!(err, rusqlite::Error::FromSqlConversionFailure(..))
                    }) =>
                {
                    continue
                }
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
                evidence.pending = Some(seed.clone());
            }
        }
    }
    Ok(())
}

// Keep first_import precedence, but retain the original anchor to validate a
// cancellation already committed by the old exclusive startup writer.
fn copy_capture_members(
    tx: &Transaction<'_>,
    seed: &str,
) -> Result<(BTreeMap<WorkKey, String>, BTreeMap<WorkKey, String>)> {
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
        let checkpoint = work_checkpoint::load(tx, seed, &phase)?;
        let bytes = serde_json::to_vec(&checkpoint)?;
        observe_metadata(checkpoint.record_digests.len(), bytes.len())?;
        ensure!(
            digest(&bytes) == expected,
            "fixed Work capture differs from its checkpoint"
        );
        let count: usize = tx.query_row(
            "SELECT count(*) FROM work_domain_eligibility WHERE seed_id=?1 AND capture_phase=?2",
            params![seed, phase],
            |row| row.get(0),
        )?;
        ensure!(
            count == checkpoint.record_digests.len(),
            "fixed Work capture member count differs"
        );
        tx.execute(
            "INSERT INTO work_seed_captures(seed_id,capture_phase) VALUES(?1,?2)",
            params![seed, phase],
        )?;
        for (typed, expected) in checkpoint.record_digests {
            let key = checkpoint_key(&typed)?;
            // The old blocker backfill could update the index digest without
            // changing the immutable checkpoint. Use the index for membership,
            // and prove the body against the checkpoint below.
            let indexed: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM work_domain_eligibility
                 WHERE seed_id=?1 AND capture_phase=?2 AND family=?3 AND record_id=?4)",
                params![seed, phase, family_name(key.family), key.id],
                |r| r.get(0),
            )?;
            ensure!(indexed, "fixed Work capture member differs");
            tx.execute(
                "INSERT INTO work_seed_members(seed_id,capture_phase,family,record_id) VALUES(?1,?2,?3,?4)",
                params![seed,phase,family_name(key.family),key.id],
            )?;
            if phase != "first_import" {
                original.insert(key.clone(), expected.clone());
            }
            effective.insert(key, expected);
        }
    }
    Ok((effective, original))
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
                .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            assert_eq!(rows, vec![("positive".to_owned(), 3, 19)]);
            assert_eq!(
                tx.query_row(
                    "SELECT prune_revision FROM work_prune_tombstones WHERE family=?1 AND record_id='prune_wins'",
                    [family_name(family)], |r| r.get::<_, i64>(0),
                )?,
                24,
            );
        }
        assert_eq!(audit.len(), 18);
        Ok(())
    }
}
