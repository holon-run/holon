//! v128 only: qualify the canonical address before retiring the shadow reads.
use super::*;
use anyhow::bail;

const FAMILIES: [SchedulingFamily; 3] = [
    SchedulingFamily::Timer,
    SchedulingFamily::TimerWake,
    SchedulingFamily::ExternalTrigger,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Reason {
    Backfilled,
    PrunedBody,
    OwnerMismatch,
    ConflictingGenerations,
    UnverifiedMember,
    NoEvidence,
    MissingBody,
}

#[derive(Default)]
struct Evidence {
    present: BTreeMap<(String, i64), i64>,
    pruned: bool,
    unverified_member: bool,
}

impl Evidence {
    fn record(&mut self, agent: &str, incarnation: i64, revision: i64) {
        let current = self
            .present
            .entry((agent.to_owned(), incarnation))
            .or_default();
        *current = (*current).max(revision);
    }
}

type EvidenceByKey = BTreeMap<SchedulingKey, Evidence>;

pub(in crate::runtime_db) fn backfill_canonical_scheduling_ownership_tx(
    tx: &Transaction<'_>,
) -> Result<()> {
    let mut keys = EvidenceByKey::new();
    let mut aliases = tx.prepare(
        "SELECT family,record_id,agent_id,identity_incarnation,revision,availability
         FROM scheduling_domain_records WHERE availability IN ('present','pruned')",
    )?;
    let mut rows = aliases.query([])?;
    while let Some(row) = rows.next()? {
        let key = historical_key(&row.get::<_, String>(0)?, row.get(1)?)?;
        let evidence = keys.entry(key).or_default();
        if row.get::<_, String>(5)? == "pruned" {
            evidence.pruned = true;
        } else {
            evidence.record(&row.get::<_, String>(2)?, row.get(3)?, row.get(4)?);
        }
    }
    backfill_acknowledged_keys(tx, &mut keys)?;
    let skipped_seeds = backfill_fixed_seeds(tx, &mut keys)?;
    let mut audit = BTreeMap::new();
    for family in FAMILIES {
        let (source, id, owner, _, _) = stored::source(family);
        let mut read = tx.prepare(&format!("SELECT {id},{owner} FROM {source} ORDER BY {id}"))?;
        let table = stored::table(family);
        let local_id = id.replace("c.", "");
        let mut update = tx.prepare(&format!(
            "UPDATE {table} SET identity_incarnation=?2,scheduling_publication_revision=?3
             WHERE {local_id}=?1 AND identity_incarnation IS NULL"
        ))?;
        let mut rows = read.query([])?;
        while let Some(row) = rows.next()? {
            let id: String = row.get(0)?;
            let owner: String = row.get(1)?;
            let mut evidence = keys
                .remove(&SchedulingKey::new(family, &id))
                .unwrap_or_default();
            let reason = if evidence.pruned {
                Reason::PrunedBody
            } else if evidence.present.keys().any(|(agent, _)| agent != &owner) {
                Reason::OwnerMismatch
            } else if evidence.present.len() > 1 {
                Reason::ConflictingGenerations
            } else if let Some(((_, incarnation), revision)) = evidence.present.pop_first() {
                ensure!(
                    incarnation > 0 && revision > 0,
                    "invalid historical Scheduling address"
                );
                ensure!(
                    update.execute(params![id, incarnation, revision])? == 1,
                    "canonical Scheduling ownership changed during upgrade"
                );
                Reason::Backfilled
            } else if evidence.unverified_member {
                Reason::UnverifiedMember
            } else {
                Reason::NoEvidence
            };
            *audit.entry((family, reason)).or_insert(0_u64) += 1;
        }
    }
    for (key, evidence) in keys {
        if !evidence.pruned || !evidence.present.is_empty() || evidence.unverified_member {
            *audit.entry((key.family, Reason::MissingBody)).or_default() += 1;
        }
    }
    tracing::info!(schema_version = 128, skipped_seeds, counts = ?audit, "migrated Scheduling ownership");
    Ok(())
}

// #4708 retired per-key writes before this migration. A persisted Present
// observation is positive, scoped evidence; a declared history slot alone
// (including a formerly foreign/pruned slot) is not.
fn backfill_acknowledged_keys(tx: &Transaction<'_>, keys: &mut EvidenceByKey) -> Result<()> {
    let mut read = tx.prepare(
        "SELECT agent_id,identity_incarnation,revision,coverage_json FROM scheduling_domain_current",
    )?;
    let mut rows = read.query([])?;
    while let Some(row) = rows.next()? {
        let agent: String = row.get(0)?;
        let incarnation: i64 = row.get(1)?;
        let revision: i64 = row.get(2)?;
        let raw: String = row.get(3)?;
        let Ok(coverage) = serde_json::from_str::<SchedulingCoverage>(&raw) else {
            tracing::warn!(schema_version = 128, agent_id = %agent, identity_incarnation = incarnation,
                "skipping malformed historical Scheduling coverage");
            continue;
        };
        if i64::try_from(coverage.revision)? != revision {
            tracing::warn!(schema_version = 128, agent_id = %agent, identity_incarnation = incarnation,
                "skipping mismatched historical Scheduling coverage revision");
            continue;
        }
        for observation in coverage.observations {
            if observation.availability == SchedulingAvailability::Present {
                keys.entry(observation.key)
                    .or_default()
                    .record(&agent, incarnation, revision);
            }
        }
    }
    Ok(())
}

fn historical_key(family: &str, id: String) -> Result<SchedulingKey> {
    let family = match family {
        "timer" => SchedulingFamily::Timer,
        "timer_wake" => SchedulingFamily::TimerWake,
        "external_trigger" => SchedulingFamily::ExternalTrigger,
        _ => bail!("invalid historical Scheduling family"),
    };
    ensure!(!id.is_empty(), "empty historical Scheduling key");
    let key = SchedulingKey::new(family, id);
    if family == SchedulingFamily::TimerWake {
        let (timer, message) = key.wake_pair()?;
        ensure!(
            key == SchedulingKey::wake(&timer, &message),
            "invalid historical Scheduling wake key"
        );
    }
    Ok(key)
}

fn is_sqlite_fatal(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<rusqlite::Error>()
        .is_some_and(|error| {
            !matches!(
                error,
                rusqlite::Error::QueryReturnedNoRows
                    | rusqlite::Error::FromSqlConversionFailure(..)
                    | rusqlite::Error::InvalidColumnType(..)
                    | rusqlite::Error::IntegralValueOutOfRange(..)
            )
        })
}

fn backfill_fixed_seeds(tx: &Transaction<'_>, keys: &mut EvidenceByKey) -> Result<u64> {
    let mut seeds = tx.prepare(
        "SELECT s.seed_id,s.agent_id,b.identity_incarnation,s.source_kind,s.roots_json,i.roots_json
         FROM episode_continuity_seeds s
         JOIN agent_episode_continuity b ON b.seed_id=s.seed_id AND b.agent_id=s.agent_id
           AND b.policy_version=s.policy_version AND b.mode='legacy_adopted'
           AND (s.identity_incarnation IS NULL OR b.identity_incarnation=s.identity_incarnation)
         LEFT JOIN episode_continuity_imports i ON i.seed_id=s.seed_id
         WHERE NOT s.import_required OR i.seed_id IS NOT NULL
         ORDER BY s.seed_id",
    )?;
    let mut rows = seeds.query([])?;
    let mut skipped = 0;
    while let Some(row) = rows.next()? {
        let seed: String = row.get(0)?;
        let agent: String = row.get(1)?;
        let incarnation: i64 = row.get(2)?;
        let source: String = row.get(3)?;
        let original: String = row.get(4)?;
        let imported: Option<String> = row.get(5)?;
        let verified = (|| {
            let mut members = load_capture(
                tx,
                &seed,
                &agent,
                if source.starts_with("upgrade_") {
                    "upgrade"
                } else {
                    "legacy_import"
                },
                &original,
            )?;
            if let Some(imported) = imported {
                members.extend(load_capture(tx, &seed, &agent, "first_import", &imported)?);
            }
            Ok::<_, anyhow::Error>(members)
        })();
        let members = match verified {
            Ok(members) => members,
            Err(error) if !is_sqlite_fatal(&error) => {
                skipped += 1;
                let mut affected = tx.prepare(
                    "SELECT m.family,m.record_id FROM scheduling_domain_captures c
                     JOIN scheduling_fixed_members m ON m.inventory_id=c.inventory_id WHERE c.seed_id=?1",
                )?;
                let mut affected = affected.query([&seed])?;
                while let Some(row) = affected.next()? {
                    if let Ok(key) = historical_key(&row.get::<_, String>(0)?, row.get(1)?) {
                        keys.entry(key).or_default().unverified_member = true;
                    }
                }
                tracing::warn!(schema_version = 128, seed_id = %seed, error = %error,
                    "skipping unverified historical Scheduling seed");
                continue;
            }
            Err(error) => return Err(error),
        };
        let mut skipped_members = 0_u64;
        for (key, expected) in members {
            let evidence = keys.entry(key.clone()).or_default();
            if evidence.pruned {
                continue;
            }
            let verified = (|| {
                let digests = qualification::fixed_digest(tx, &expected, &key)?
                    .context("verified Scheduling member missing")?;
                let stored = stored::read_stored(tx, &key, &agent, None)?
                    .context("historical Scheduling body missing")?;
                ensure!(
                    (stored.content, stored.projection) == digests,
                    "historical Scheduling body changed"
                );
                Ok::<_, anyhow::Error>(())
            })();
            match verified {
                Ok(()) => evidence.record(&agent, incarnation, 1),
                Err(error) if !is_sqlite_fatal(&error) => {
                    evidence.unverified_member = true;
                    skipped_members += 1;
                }
                Err(error) => return Err(error),
            }
        }
        if skipped_members > 0 {
            tracing::warn!(schema_version = 128, seed_id = %seed, skipped_members,
                "skipping unverified historical Scheduling members");
        }
    }
    Ok(skipped)
}

fn load_capture(
    tx: &Transaction<'_>,
    seed: &str,
    agent: &str,
    phase: &str,
    raw: &str,
) -> Result<BTreeMap<SchedulingKey, Arc<SchedulingContinuityCheckpoint>>> {
    let value: serde_json::Value = serde_json::from_str(raw)?;
    let checkpoint: SchedulingContinuityCheckpoint = serde_json::from_value(
        value
            .get("scheduling_domain_checkpoint")
            .context("Scheduling checkpoint missing")?
            .clone(),
    )?;
    ensure!(
        checkpoint.agent_id == agent,
        "Scheduling checkpoint owner differs"
    );
    let captured: Option<String> = tx.query_row(
        "SELECT inventory_id FROM scheduling_domain_captures WHERE seed_id=?1 AND capture_phase=?2",
        params![seed, phase],
        |r| r.get(0),
    ).optional()?;
    ensure!(
        captured.as_ref() == Some(&checkpoint.inventory_id),
        "Scheduling checkpoint binding differs"
    );
    qualification::validate_manifest(tx, &checkpoint)?;
    let table_json: String = tx.query_row(
        "SELECT tables_json FROM scheduling_fixed_manifests WHERE inventory_id=?1",
        [&checkpoint.inventory_id],
        |r| r.get(0),
    )?;
    let mut hash = Sha256::new();
    hash.update(table_json.as_bytes());
    let checkpoint = Arc::new(checkpoint);
    let mut read = tx.prepare(
        "SELECT family,record_id,content_digest,projection_digest,status,sort_at,created_at
         FROM scheduling_fixed_members WHERE inventory_id=?1 ORDER BY family,record_id",
    )?;
    let mut rows = read.query([&checkpoint.inventory_id])?;
    let mut members = BTreeMap::new();
    let mut metadata_bytes = 0_u64;
    while let Some(row) = rows.next()? {
        let fields: [String; 7] = [
            row.get(0)?,
            row.get(1)?,
            row.get(2)?,
            row.get(3)?,
            row.get(4)?,
            row.get(5)?,
            row.get(6)?,
        ];
        let key = historical_key(&fields[0], fields[1].clone())?;
        ensure!(
            checkpoint.observed_tables.contains(&key.family),
            "Scheduling member outside checkpoint tables"
        );
        ensure!(
            fields[2].len() == 64 && fields[3].len() == 64,
            "invalid Scheduling member digest"
        );
        hash.update(serde_json::to_vec(&fields)?);
        metadata_bytes += 128 + u64::try_from(fields[1..].iter().map(String::len).sum::<usize>())?;
        members.insert(key, Arc::clone(&checkpoint));
    }
    ensure!(
        checkpoint.member_count == u64::try_from(members.len())?
            && checkpoint.metadata_bytes == metadata_bytes
            && checkpoint.content_digest == format!("{:x}", hash.finalize()),
        "Scheduling manifest count, size or digest differs"
    );
    Ok(members)
}
