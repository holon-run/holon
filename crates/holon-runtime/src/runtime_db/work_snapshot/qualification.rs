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

fn checkpoint_typed_key(key: &WorkKey) -> String {
    let prefix = match key.family {
        WorkFamily::Work => "work_item",
        WorkFamily::Wait => "wait",
        WorkFamily::Frame => "continuation",
    };
    format!("{prefix}:{}", key.id)
}

pub(super) fn manifests(
    tx: &Transaction<'_>,
    seed: Option<&str>,
) -> Result<Vec<WorkContinuityCheckpoint>> {
    let Some(seed) = seed else {
        return Ok(Vec::new());
    };
    let source_kind: String = tx.query_row(
        "SELECT source_kind FROM episode_continuity_seeds WHERE seed_id=?1",
        [seed],
        |row| row.get(0),
    )?;
    let base_phase = if source_kind.starts_with("upgrade_") {
        "upgrade"
    } else {
        "legacy_import"
    };
    let mut out = vec![work_checkpoint::load(tx, seed, base_phase)?];
    let imported: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM episode_continuity_imports WHERE seed_id=?1)",
        [seed],
        |row| row.get(0),
    )?;
    if imported {
        out.push(work_checkpoint::load(tx, seed, "first_import")?);
    }
    Ok(out)
}

pub(super) fn manifests_contain(manifests: &[WorkContinuityCheckpoint], key: &WorkKey) -> bool {
    if manifests.is_empty() {
        return false;
    }
    let typed = checkpoint_typed_key(key);
    manifests
        .iter()
        .any(|manifest| manifest.record_digests.contains_key(&typed))
}

pub(super) fn known_anywhere(tx: &Transaction<'_>, key: &WorkKey) -> Result<bool> {
    let (table, id) = family_table(key.family);
    Ok(tx.query_row(
        &format!(
            "SELECT EXISTS(
            SELECT 1 FROM {table} WHERE {id}=?2 AND identity_incarnation IS NOT NULL
            UNION ALL SELECT 1 FROM work_prune_tombstones WHERE family=?1 AND record_id=?2)"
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
