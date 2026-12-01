use super::super::episode_snapshot::work_checkpoint::{self, WorkContinuityCheckpoint};
use super::*;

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
    let previous:Option<String>=tx.query_row("SELECT metadata_digest FROM work_domain_captures WHERE seed_id=?1 AND capture_phase=?2",params![seed,phase],|row|row.get(0)).optional()?;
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
        tx.execute("INSERT INTO work_domain_eligibility(seed_id,capture_phase,family,record_id,content_digest) VALUES(?1,?2,?3,?4,?5)",params![seed,phase,family_name(key.family),key.id,digest])?;
    }
    Ok(())
}

pub(in crate::runtime_db) fn capture_work_domain_seed_if_ready_tx(
    tx: &Transaction<'_>,
    seed: &str,
    phase: &str,
) -> Result<()> {
    if !ownership_schema_ready(tx)? {
        return Ok(());
    }
    let checkpoint = work_checkpoint::load(tx, seed, phase)?;
    observe_metadata(
        checkpoint.record_digests.len(),
        serde_json::to_vec(&checkpoint)?.len(),
    )?;
    let inserted = tx.execute(
        "INSERT INTO work_seed_captures(seed_id,capture_phase) VALUES(?1,?2)
         ON CONFLICT(seed_id,capture_phase) DO NOTHING",
        params![seed, phase],
    )?;
    if inserted == 0 {
        return check_fixed_members(tx, seed, phase, &checkpoint);
    }
    let agent: String = tx.query_row(
        "SELECT agent_id FROM episode_continuity_seeds WHERE seed_id=?1",
        [seed],
        |r| r.get(0),
    )?;
    for (typed, expected) in &checkpoint.record_digests {
        let key = checkpoint_key(typed)?;
        tx.execute(
            "INSERT INTO work_seed_members(seed_id,capture_phase,family,record_id) VALUES(?1,?2,?3,?4)",
            params![seed, phase, family_name(key.family), key.id],
        )?;
        if is_pruned_anywhere(tx, &key)? {
            continue;
        }
        let Some(stored) = stored_on(tx, &agent, &key)? else {
            continue;
        };
        if stored.digest() == *expected {
            let (table, id) = family_table(key.family);
            tx.execute(
                &format!(
                    "UPDATE {table} SET work_pending_seed_id=?3 WHERE {id}=?1 AND agent_id=?2
                          AND identity_incarnation IS NULL AND work_pending_seed_id IS NULL"
                ),
                params![key.id, agent, seed],
            )?;
        }
    }
    Ok(())
}

pub(super) fn ownership_schema_ready(tx: &Transaction<'_>) -> Result<bool> {
    Ok(tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='work_seed_captures')",
        [],
        |r| r.get(0),
    )?)
}

/// Consume the canonical pending grants only inside the durable binding transaction.
pub(in crate::runtime_db) fn bind_fixed_work_seed_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
) -> Result<()> {
    if !ownership_schema_ready(tx)? {
        return Ok(());
    }
    let bound: Option<(String, bool, bool)> = tx
        .query_row(
            "SELECT s.seed_id,s.import_required,i.seed_id IS NOT NULL
         FROM agent_episode_continuity b
         JOIN episode_continuity_seeds s ON s.seed_id=b.seed_id
         LEFT JOIN episode_continuity_imports i ON i.seed_id=s.seed_id
         WHERE b.agent_id=?1 AND b.identity_incarnation=?2 AND b.mode='legacy_adopted'
           AND b.policy_version=s.policy_version AND s.agent_id=b.agent_id
           AND (s.identity_incarnation IS NULL OR s.identity_incarnation=b.identity_incarnation)",
            params![scope.agent_id, scope.identity_incarnation],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((seed, import_required, imported)) = bound else {
        return Ok(());
    };
    if import_required && !imported {
        return Ok(());
    }
    if imported {
        capture_work_domain_seed_if_ready_tx(tx, &seed, "first_import")?;
    }
    manifests(tx, Some(&seed))?;
    for family in [WorkFamily::Work, WorkFamily::Wait, WorkFamily::Frame] {
        let (table, id) = family_table(family);
        tx.execute(
            &format!("UPDATE {table} AS c
                      SET identity_incarnation=?2,work_publication_revision=1,work_pending_seed_id=NULL
                      WHERE agent_id=?1 AND identity_incarnation IS NULL AND work_pending_seed_id=?3
                        AND EXISTS(SELECT 1 FROM work_seed_members m WHERE m.seed_id=?3 AND m.family=?4 AND m.record_id=c.{id})
                        AND NOT EXISTS(SELECT 1 FROM work_prune_tombstones p WHERE p.family=?4 AND p.record_id=c.{id})"),
            params![scope.agent_id, scope.identity_incarnation, seed, family_name(family)],
        )?;
    }
    Ok(())
}

fn check_fixed_members(
    tx: &Transaction<'_>,
    seed: &str,
    phase: &str,
    checkpoint: &WorkContinuityCheckpoint,
) -> Result<()> {
    let count: usize = tx.query_row(
        "SELECT count(*) FROM work_seed_members WHERE seed_id=?1 AND capture_phase=?2",
        params![seed, phase],
        |r| r.get(0),
    )?;
    ensure!(
        count == checkpoint.record_digests.len(),
        "fixed Work member count changed"
    );
    let mut member = tx.prepare_cached(
        "SELECT EXISTS(SELECT 1 FROM work_seed_members WHERE seed_id=?1 AND capture_phase=?2 AND family=?3 AND record_id=?4)",
    )?;
    for typed in checkpoint.record_digests.keys() {
        let key = checkpoint_key(typed)?;
        ensure!(
            member.query_row(params![seed, phase, family_name(key.family), key.id], |r| r
                .get::<_, bool>(0))?,
            "fixed Work member changed"
        );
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

pub(super) fn fixed_member(tx: &Transaction<'_>, seed: &str, key: &WorkKey) -> Result<bool> {
    Ok(tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM work_seed_members WHERE seed_id=?1 AND family=?2 AND record_id=?3)",
        params![seed, family_name(key.family), key.id],
        |row| row.get(0),
    )?)
}

pub(super) fn manifests(
    tx: &Transaction<'_>,
    seed: Option<&str>,
) -> Result<Vec<WorkContinuityCheckpoint>> {
    let Some(seed) = seed else {
        return Ok(Vec::new());
    };
    let mut query=tx.prepare("SELECT capture_phase FROM work_seed_captures WHERE seed_id=?1 ORDER BY CASE capture_phase WHEN 'first_import' THEN 1 ELSE 0 END")?;
    let phases = query
        .query_map([seed], |row| row.get::<_, String>(0))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    ensure!(
        !phases.is_empty(),
        "bound fixed Work manifest was not captured"
    );
    phases
        .into_iter()
        .map(|phase| {
            let checkpoint = work_checkpoint::load(tx, seed, &phase)?;
            check_fixed_members(tx, seed, &phase, &checkpoint)?;
            Ok(checkpoint)
        })
        .collect()
}

pub(super) fn known_anywhere(tx: &Transaction<'_>, key: &WorkKey) -> Result<bool> {
    let (table, id) = family_table(key.family);
    Ok(tx.query_row(
        &format!(
            "SELECT EXISTS(
            SELECT 1 FROM {table} WHERE {id}=?2 AND identity_incarnation IS NOT NULL
            UNION ALL SELECT 1 FROM work_prune_tombstones WHERE family=?1 AND record_id=?2
            UNION ALL SELECT 1 FROM work_seed_members WHERE family=?1 AND record_id=?2)"
        ),
        params![family_name(key.family), key.id],
        |row| row.get(0),
    )?)
}

pub(super) fn validate_member(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    key: &WorkKey,
) -> Result<u64> {
    ensure!(!is_pruned_anywhere(tx, key)?, "Work ID is pruned");
    Ok(publication(tx, scope, key)?
        .ok_or_else(|| WorkSnapshotError::NeedsPreparation(key.clone()))?
        .revision)
}
