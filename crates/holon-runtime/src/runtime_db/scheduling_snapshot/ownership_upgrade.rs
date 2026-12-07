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
                let digests = fixed_digest(tx, &expected, &key)?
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
    validate_manifest(tx, &checkpoint)?;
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

/// Runs only in the original fixed cutover/import actor (`< v128`).
pub(in crate::runtime_db) fn capture_fixed_checkpoint_on(
    connection: &Connection,
    agent: &str,
    tables: Option<&BTreeSet<String>>,
    original: Option<&SchedulingContinuityCheckpoint>,
) -> Result<SchedulingContinuityCheckpoint> {
    connection.execute_batch(SCHEDULING_SCHEMA)?;
    if let Some(original) = original {
        validate_manifest(connection, original)?;
        ensure!(
            original.agent_id == agent,
            "Scheduling import owner changed"
        );
    }
    let id = crate::ids::runtime_id("scheduling_fixed");
    let mut observed = BTreeSet::new();
    for family in [
        SchedulingFamily::Timer,
        SchedulingFamily::TimerWake,
        SchedulingFamily::ExternalTrigger,
    ] {
        if tables.is_none_or(|t| t.contains(stored::table(family)))
            && (family != SchedulingFamily::TimerWake
                || tables.is_none_or(|t| t.contains("timers")))
        {
            observed.insert(family);
        }
    }
    let table_json = serde_json::to_string(&observed)?;
    connection.execute("INSERT INTO scheduling_fixed_manifests(inventory_id,agent_id,tables_json,member_count,metadata_bytes,content_digest,sealed) VALUES(?1,?2,?3,0,0,?4,0)",params![id,agent,table_json,"0".repeat(64)])?;
    let mut metadata = 0usize;
    let mut count = 0u64;
    for family in observed.iter().copied() {
        let (from, key, owner, _, sort) = stored::source(family);
        let predicate = if original.is_some() {
            format!("({key} IN(SELECT record_id FROM scheduling_fixed_members WHERE inventory_id=?2 AND family='{}') OR {key} IN(SELECT record_id FROM scheduling_import_inventory WHERE agent_id=?1 AND family='{}'))",family_name(family),family_name(family))
        } else {
            "1".into()
        };
        let sql = format!("SELECT COUNT(*),COALESCE(SUM(length(CAST({key} AS BLOB))+length(CAST(c.status AS BLOB))+length(CAST({sort} AS BLOB))+length(CAST(c.created_at AS BLOB))+512),0) FROM {from} WHERE {owner}=?1 AND {predicate}");
        let original_id = original.map(|x| x.inventory_id.as_str());
        let _estimated: usize = if original.is_some() {
            connection.query_row(&sql, params![agent, original_id], |r| r.get(1))?
        } else {
            connection.query_row(&sql, [agent], |r| r.get(1))?
        };

        let sql =
            format!("SELECT {key} FROM {from} WHERE {owner}=?1 AND {predicate} ORDER BY {key}");
        let mut statement = connection.prepare(&sql)?;
        let mut rows = if original.is_some() {
            statement.query(params![agent, original_id])?
        } else {
            statement.query([agent])?
        };
        while let Some(row) = rows.next()? {
            let key = SchedulingKey::new(family, row.get::<_, String>(0)?);
            let stored = stored::read_stored(connection, &key, agent, None)?
                .context("fixed Scheduling row missing")?;
            let chosen = if let Some(original) = original {
                let received: Option<(String, String)> = connection
                    .query_row(
                        "SELECT content_digest,projection_digest FROM scheduling_import_inventory WHERE agent_id=?1 AND family=?2 AND record_id=?3",
                        params![agent, family_name(family), key.id],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()?;
                if received.as_ref() == Some(&(stored.content.clone(), stored.projection.clone())) {
                    received.unwrap()
                } else if let Some(fixed) = fixed_digest(connection, original, &key)? {
                    fixed
                } else {
                    continue;
                }
            } else {
                (stored.content.clone(), stored.projection.clone())
            };
            let size = usize::try_from(serialized_bytes(&(
                &key,
                &chosen,
                &stored.status,
                &stored.sort_at,
                &stored.created_at,
            ))?)?;
            metadata = metadata
                .checked_add(size)
                .context("fixed Scheduling metadata overflow")?;
            count = count
                .checked_add(1)
                .context("fixed Scheduling member count overflow")?;
            connection.execute("INSERT INTO scheduling_fixed_members(inventory_id,family,record_id,content_digest,projection_digest,status,sort_at,created_at) VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",params![id,family_name(family),key.id,chosen.0,chosen.1,stored.status,stored.sort_at,stored.created_at])?;
        }
    }
    if let Some(original) = original {
        connection.execute("INSERT OR IGNORE INTO scheduling_fixed_members SELECT ?1,family,record_id,content_digest,projection_digest,status,sort_at,created_at FROM scheduling_fixed_members WHERE inventory_id=?2",params![id,original.inventory_id])?;
    }
    let (actual_count, actual_bytes): (u64, usize) = connection.query_row("SELECT COUNT(*),COALESCE(SUM(length(CAST(record_id AS BLOB))+length(CAST(content_digest AS BLOB))+length(CAST(projection_digest AS BLOB))+length(CAST(status AS BLOB))+length(CAST(sort_at AS BLOB))+length(CAST(created_at AS BLOB))+128),0) FROM scheduling_fixed_members WHERE inventory_id=?1",[&id],|r|Ok((r.get(0)?,r.get(1)?)))?;

    let mut hash = Sha256::new();
    hash.update(table_json.as_bytes());
    let mut statement = connection.prepare("SELECT family,record_id,content_digest,projection_digest,status,sort_at,created_at FROM scheduling_fixed_members WHERE inventory_id=?1 ORDER BY family,record_id")?;
    let mut rows = statement.query([&id])?;
    while let Some(row) = rows.next()? {
        let fields: (String, String, String, String, String, String, String) = (
            row.get(0)?,
            row.get(1)?,
            row.get(2)?,
            row.get(3)?,
            row.get(4)?,
            row.get(5)?,
            row.get(6)?,
        );
        hash.update(serde_json::to_vec(&fields)?);
    }
    let content = format!("{:x}", hash.finalize());
    connection.execute("UPDATE scheduling_fixed_manifests SET member_count=?2,metadata_bytes=?3,content_digest=?4,sealed=1 WHERE inventory_id=?1 AND sealed=0",params![id,actual_count,actual_bytes,content])?;
    Ok(SchedulingContinuityCheckpoint {
        policy_version: 1,
        inventory_id: id,
        agent_id: agent.to_owned(),
        observed_tables: observed,
        member_count: actual_count,
        metadata_bytes: u64::try_from(actual_bytes)?,
        content_digest: content,
    })
}

fn validate_manifest(
    connection: &Connection,
    checkpoint: &SchedulingContinuityCheckpoint,
) -> Result<()> {
    ensure!(
        checkpoint.policy_version == 1 && checkpoint.content_digest.len() == 64,
        "invalid Scheduling fixed checkpoint"
    );
    let (length, agent_length, digest_length): (usize, usize, usize) = connection.query_row("SELECT length(CAST(tables_json AS BLOB)),length(CAST(agent_id AS BLOB)),length(CAST(content_digest AS BLOB)) FROM scheduling_fixed_manifests WHERE inventory_id=?1",[&checkpoint.inventory_id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?)))?;
    ensure!(
        length <= 1024 && agent_length == checkpoint.agent_id.len() && digest_length == 64,
        "Scheduling fixed manifest scalar differs"
    );
    let value: (String, String, u64, u64, String, bool) = connection.query_row("SELECT agent_id,tables_json,member_count,metadata_bytes,content_digest,sealed FROM scheduling_fixed_manifests WHERE inventory_id=?1",[&checkpoint.inventory_id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?)))?;
    ensure!(
        value.0 == checkpoint.agent_id
            && serde_json::from_str::<BTreeSet<SchedulingFamily>>(&value.1)?
                == checkpoint.observed_tables
            && value.2 == checkpoint.member_count
            && value.3 == checkpoint.metadata_bytes
            && value.4 == checkpoint.content_digest
            && value.5,
        "Scheduling fixed manifest changed"
    );
    Ok(())
}

fn fixed_digest(
    connection: &Connection,
    checkpoint: &SchedulingContinuityCheckpoint,
    key: &SchedulingKey,
) -> Result<Option<(String, String)>> {
    let mut statement = connection.prepare("SELECT length(CAST(content_digest AS BLOB)),length(CAST(projection_digest AS BLOB)),content_digest,projection_digest FROM scheduling_fixed_members WHERE inventory_id=?1 AND family=?2 AND record_id=?3")?;
    let mut rows = statement.query(params![
        checkpoint.inventory_id,
        family_name(key.family),
        key.id
    ])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    ensure!(
        row.get::<_, usize>(0)? == 64 && row.get::<_, usize>(1)? == 64,
        "Scheduling fixed digest length changed"
    );
    let frozen: (String, String) = (row.get(2)?, row.get(3)?);
    drop(rows);
    drop(statement);
    let mut overlays = connection.prepare("SELECT length(CAST(o.original_content_digest AS BLOB)),length(CAST(o.original_projection_digest AS BLOB)),length(CAST(o.content_digest AS BLOB)),length(CAST(o.projection_digest AS BLOB)),o.original_content_digest,o.original_projection_digest,o.content_digest,o.projection_digest,o.revision,EXISTS(SELECT 1 FROM scheduling_domain_captures original JOIN scheduling_fixed_members m ON m.inventory_id=original.inventory_id WHERE original.seed_id=o.seed_id AND m.family=o.family AND m.record_id=o.record_id AND m.content_digest=o.original_content_digest AND m.projection_digest=o.original_projection_digest) FROM scheduling_seed_recovery_current o JOIN scheduling_domain_captures c ON c.seed_id=o.seed_id JOIN episode_continuity_seeds s ON s.seed_id=o.seed_id WHERE c.inventory_id=?1 AND o.family=?2 AND o.record_id=?3 AND s.agent_id=?4 AND s.identity_incarnation IS NULL AND s.source_kind IN ('upgrade_unbound','legacy_state_import')")?;
    let mut rows = overlays.query(params![
        checkpoint.inventory_id,
        family_name(key.family),
        key.id,
        checkpoint.agent_id
    ])?;
    let Some(row) = rows.next()? else {
        return Ok(Some(frozen));
    };
    ensure!(
        (0..4).all(|i| row.get::<_, usize>(i).ok() == Some(64)),
        "Scheduling seed overlay digest length changed"
    );
    ensure!(
        row.get::<_, u64>(8)? > 0 && row.get::<_, bool>(9)?,
        "Scheduling seed overlay lost its original fixed anchor"
    );
    let original: (String, String) = (row.get(4)?, row.get(5)?);
    let current: (String, String) = (row.get(6)?, row.get(7)?);
    ensure!(
        frozen == original || frozen == current,
        "Scheduling fixed overlay does not match this checkpoint"
    );
    ensure!(
        rows.next()?.is_none(),
        "Scheduling fixed overlay has multiple seed owners"
    );
    Ok(Some(current))
}

pub(in crate::runtime_db) fn consume_scheduling_upgrade_tx(tx: &Transaction<'_>) -> Result<()> {
    let mut statement =
        tx.prepare("SELECT seed_id,source_kind FROM episode_continuity_seeds ORDER BY seed_id")?;
    let rows = statement
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (seed, kind) in rows {
        capture_scheduling_seed_if_ready_tx(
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
            |r| r.get(0),
        )?;
        if imported {
            capture_scheduling_seed_if_ready_tx(tx, &seed, "first_import")?;
        }
    }
    Ok(())
}

pub(in crate::runtime_db) fn capture_scheduling_seed_if_ready_tx(
    tx: &Transaction<'_>,
    seed: &str,
    phase: &str,
) -> Result<()> {
    let ready: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name='scheduling_domain_captures' AND type='table')",
        [],
        |r| r.get(0),
    )?;
    if !ready {
        return Ok(());
    }
    let table = if phase == "first_import" {
        "episode_continuity_imports"
    } else {
        "episode_continuity_seeds"
    };
    let raw: String = tx.query_row(
        &format!("SELECT roots_json FROM {table} WHERE seed_id=?1"),
        [seed],
        |r| r.get(0),
    )?;
    let value: serde_json::Value = serde_json::from_str(&raw)?;
    let checkpoint: SchedulingContinuityCheckpoint = serde_json::from_value(
        value
            .get("scheduling_domain_checkpoint")
            .context("original Scheduling checkpoint missing; later recapture forbidden")?
            .clone(),
    )?;
    validate_manifest(tx, &checkpoint)?;
    tx.execute(
        "INSERT INTO scheduling_domain_captures(seed_id,capture_phase,inventory_id) VALUES(?1,?2,?3) ON CONFLICT DO NOTHING",
        params![seed, phase, checkpoint.inventory_id],
    )?;
    let actual: String = tx.query_row(
        "SELECT inventory_id FROM scheduling_domain_captures WHERE seed_id=?1 AND capture_phase=?2",
        params![seed, phase],
        |r| r.get(0),
    )?;
    ensure!(
        actual == checkpoint.inventory_id,
        "Scheduling fixed phase cannot be replaced"
    );
    Ok(())
}
