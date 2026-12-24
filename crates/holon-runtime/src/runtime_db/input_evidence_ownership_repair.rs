//! v132 repairs ownership in place, before any runtime evidence reads.
use anyhow::{ensure, Context, Result};
use chrono::{DateTime, Utc};
use holon_storage::episode_continuity::bytes_digest;
use holon_storage::migrations::{V133IndexValidationError, V133Progress};
use rusqlite::{params, OptionalExtension, Transaction};

use super::input_evidence_ownership_upgrade::{
    capture_digest_matches_tx, historical_error, validate_canonical, Fingerprint, TABLES,
};
use super::EvidencePass;
use crate::runtime_db::input_evidence_snapshot::legacy_recovery::validate_seed_overlay_on;
use crate::{
    runtime::resident_input_evidence::{InputEvidenceFamily as Family, InputEvidenceKey as Key},
    types::{
        AgentIdentityRecord, AgentRegistryStatus, MessageEnvelope, QueueEntryRecord,
        QueueEntryStatus,
    },
};

pub(super) fn repair_tx(tx: &Transaction<'_>, pass: &mut EvidencePass) -> Result<()> {
    // When v132 and v133 are both pending, decide each unresolved current
    // record once. An existing v132 ledger entry always uses standalone reclaim.
    let boundary = if pass.consolidate {
        upgrade_boundary(tx)?
    } else {
        None
    };
    let mut identities = tx.prepare(
        "SELECT agent_id,status,payload_json FROM agent_identities
         WHERE status IN ('active','deleting')",
    )?;
    let mut identities = identities.query([])?;
    let now = Utc::now();
    while let Some(row) = identities.next()? {
        let agent = row.get_ref(0)?.as_str()?;
        let status = row.get_ref(1)?.as_str()?;
        let Ok(identity) =
            serde_json::from_slice::<AgentIdentityRecord>(row.get_ref(2)?.as_bytes()?)
        else {
            continue;
        };
        if identity.agent_id != agent
            || identity.incarnation == 0
            || !matches!(
                (status, &identity.status),
                ("active", AgentRegistryStatus::Active)
                    | ("deleting", AgentRegistryStatus::Deleting)
            )
        {
            continue;
        }
        let incarnation = i64::try_from(identity.incarnation)?;
        if identity.status == AgentRegistryStatus::Active {
            repair_queue_tx(tx, agent, incarnation, now)?;
        }
        let reclaim_seed = if pass.consolidate {
            verified_bound_seed_tx(tx, agent, incarnation, boundary.as_deref())?
        } else {
            None
        };
        repair_history_tx(tx, agent, incarnation, now, reclaim_seed.as_deref(), pass)?;
    }
    pass.repaired_current = pass.consolidate;
    Ok(())
}

fn repair_queue_tx(
    tx: &Transaction<'_>,
    agent: &str,
    incarnation: i64,
    now: DateTime<Utc>,
) -> Result<()> {
    // Queue status is mutable. Close each page before changing the queue.
    let mut after = String::new();
    loop {
        let mut candidates = tx.prepare_cached(
            "SELECT q.message_id,q.status,q.payload_json,
                COALESCE(p.prune_revision,c.revision,1)
         FROM queue_entries q
         LEFT JOIN messages m ON m.evidence_id=q.message_id AND m.agent_id=q.agent_id
         LEFT JOIN input_evidence_current c ON c.agent_id=q.agent_id
            AND c.identity_incarnation=q.identity_incarnation AND c.family='message'
            AND c.record_id=q.message_id AND typeof(c.revision)='integer' AND c.revision>0
         LEFT JOIN input_evidence_prune_tombstones p ON p.agent_id=q.agent_id
            AND p.identity_incarnation=q.identity_incarnation AND p.family='message'
            AND p.record_id=q.message_id
         WHERE q.agent_id=?1 AND q.identity_incarnation=?2
           AND q.status IN ('queued','interrupted') AND m.identity_incarnation IS NULL
           AND q.message_id >= ?3 ORDER BY q.message_id LIMIT 64",
        )?;
        let candidates = candidates
            .query_map(params![agent, incarnation, after], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, i64>(3)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let Some(last) = candidates.last() else {
            break;
        };
        after.clone_from(&last.0);
        // The last row is now either bound or quarantined, so >= will skip it.
        for (id, status, queue_json, revision) in candidates {
            let mut queue: QueueEntryRecord = serde_json::from_str(&queue_json)?;
            ensure!(
                queue.agent_id == agent
                    && queue.message_id == id
                    && matches!(
                        (status.as_str(), &queue.status),
                        ("queued", QueueEntryStatus::Queued)
                            | ("interrupted", QueueEntryStatus::Interrupted)
                    ),
                "v132 queue column and payload identity/status differ"
            );
            let consumed = is_consumed_tx(tx, agent, &id)?;
            // Large canonical bodies are fetched one at a time, outside the queue page.
            let body = tx
                .prepare_cached(
                    "SELECT payload_json,content_hash FROM messages
                     WHERE agent_id=?1 AND evidence_id=?2",
                )?
                .query_row(params![agent, id], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
                })
                .optional()?;
            let valid = body.as_ref().is_some_and(|(payload, hash)| {
                serde_json::from_str::<MessageEnvelope>(payload)
                    .is_ok_and(|message| message.agent_id == agent && message.id == id)
                    && hash
                        .as_deref()
                        .and_then(|hash| hash.strip_prefix("sha256:"))
                        == Some(bytes_digest(payload.as_bytes()).as_str())
            });
            if !consumed && valid {
                tx.execute(
                    "DELETE FROM input_evidence_prune_tombstones WHERE agent_id=?1
                 AND identity_incarnation=?2 AND family='message' AND record_id=?3",
                    params![agent, incarnation, id],
                )?;
                ensure!(
                    restore_current_tx(tx, agent, incarnation, Family::Message, &id, revision)?,
                    "v132 live Message disappeared during repair"
                );
                record_audit_tx(
                    tx,
                    agent,
                    incarnation,
                    "message",
                    &id,
                    revision,
                    "recovered",
                    "v132_restored_unconsumed_queue_message",
                    now,
                )?;
            } else {
                queue.status = QueueEntryStatus::Quarantined;
                queue.updated_at = queue.updated_at.max(now);
                let changed = tx.execute(
                    "UPDATE queue_entries SET status='quarantined',updated_at=?4,payload_json=?5
                 WHERE agent_id=?1 AND identity_incarnation=?2 AND message_id=?3
                   AND status IN ('queued','interrupted')",
                    params![
                        agent,
                        incarnation,
                        id,
                        queue.updated_at.to_rfc3339(),
                        serde_json::to_string(&queue)?
                    ],
                )?;
                ensure!(changed == 1, "v132 queue entry disappeared during repair");
                preserve_absence_tx(tx, agent, incarnation, "message", &id, revision)?;
                let reason = if consumed {
                    "v132_quarantined_consumed_queue_message"
                } else {
                    "v132_quarantined_invalid_queue_message"
                };
                record_audit_tx(
                    tx,
                    agent,
                    incarnation,
                    "message",
                    &id,
                    revision,
                    "degraded",
                    reason,
                    now,
                )?;
            }
        }
    }
    Ok(())
}

fn is_consumed_tx(tx: &Transaction<'_>, agent: &str, message: &str) -> Result<bool> {
    // Older turns may lack a canonical owner stamp or an assignment. A
    // matching durable reference is still sufficient to rule out re-execution.
    Ok(tx
        .prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM conversation_input_assignments
                       WHERE agent_id=?1 AND message_id=?2)
            OR EXISTS(SELECT 1 FROM turn_records WHERE agent_id=?1 AND trigger_message_id=?2)
            OR EXISTS(SELECT 1 FROM turn_records t, json_each(
                        CASE WHEN json_valid(t.payload_json) THEN t.payload_json END,
                        '$.input_message_ids') j
                      WHERE t.agent_id=?1 AND j.type='text' AND j.value=?2)",
        )?
        .query_row(params![agent, message], |row| row.get(0))?)
}

fn restore_current_tx(
    tx: &Transaction<'_>,
    agent: &str,
    incarnation: i64,
    family: Family,
    id: &str,
    revision: i64,
) -> Result<bool> {
    let (_, table, key) = TABLES[family as usize];
    let updated = tx
        .prepare_cached(&format!(
            "UPDATE {table} SET identity_incarnation=?2,input_evidence_revision=?4,
              input_evidence_birth_seq=(
                  SELECT b.birth_seq FROM input_query_birth_members b
                  JOIN input_query_birth_cursors c USING(agent_id,identity_incarnation)
                  WHERE b.agent_id=?1 AND b.identity_incarnation=?2 AND b.family=?5
                    AND b.record_id=?3 AND b.birth_seq>0 AND b.birth_seq<=c.high_water)
             WHERE agent_id=?1 AND {key}=?3 AND identity_incarnation IS NULL",
        ))?
        .execute(params![agent, incarnation, id, revision, family.as_str()])?;
    Ok(updated == 1)
}

fn repair_history_tx(
    tx: &Transaction<'_>,
    agent: &str,
    incarnation: i64,
    now: DateTime<Utc>,
    reclaim_seed: Option<&str>,
    pass: &EvidencePass,
) -> Result<()> {
    let binding = tx
        .prepare_cached(
            "SELECT mode,seed_id FROM agent_episode_continuity
             WHERE agent_id=?1 AND identity_incarnation=?2 AND policy_version=1",
        )?
        .query_row(params![agent, incarnation], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
        })
        .optional()?;
    let Some((mode, seed)) = binding else {
        return Ok(());
    };
    if !matches!(
        (mode.as_str(), seed.as_deref()),
        ("fresh_empty", None) | ("legacy_adopted", Some(_))
    ) {
        return Ok(());
    }

    let checks = pass.checks(agent, incarnation, seed.as_deref());
    if checks.is_some_and(|checks| checks.current_complete) {
        return Ok(());
    }
    let mut verified_captures = checks
        .map(|checks| checks.seals.clone())
        .unwrap_or_default();
    for (family, table, key) in TABLES {
        let family_name = family.as_str();
        let mut candidates = tx.prepare(&format!(
            "SELECT c.record_id,c.revision,c.qualification,c.seed_id,c.content_digest,r.payload_json,
                    c.fingerprint_json,r.identity_incarnation
             FROM input_evidence_current c
             LEFT JOIN {table} r ON r.agent_id=c.agent_id AND r.{key}=c.record_id
             WHERE c.agent_id=?1 AND c.identity_incarnation=?2 AND c.family=?3
               AND c.availability='present' AND typeof(c.revision)='integer'
               AND c.revision>0 AND c.record_id<>''
               AND (r.identity_incarnation IS NULL OR r.identity_incarnation<>?2)
               AND NOT EXISTS (
                   SELECT 1 FROM input_evidence_prune_tombstones p
                   WHERE p.agent_id=c.agent_id AND p.identity_incarnation=c.identity_incarnation
                     AND p.family=c.family AND p.record_id=c.record_id)
               AND NOT EXISTS (
                   SELECT 1 FROM queue_entries q WHERE c.family='message'
                     AND q.agent_id=c.agent_id AND q.message_id=c.record_id
                     AND q.identity_incarnation=c.identity_incarnation
                     AND q.status IN ('queued','interrupted','dequeued','interjected'))",
        ))?;
        let mut rows = candidates.query(params![agent, incarnation, family_name])?;
        while let Some(row) = rows.next()? {
            let id = row.get_ref(0)?.as_str()?;
            let revision = row.get(1)?;
            let qualification = row.get_ref(2)?.as_str()?;
            let candidate_seed: Option<String> = row.get(3)?;
            let digest = row.get_ref(4)?.as_str().ok();
            let payload = row.get_ref(5)?.as_str().ok();
            let payload_digest_matches = payload.zip(digest).is_some_and(|(payload, digest)| {
                bytes_digest(payload.as_bytes()) == digest
                    && serde_json::from_str::<serde_json::Value>(payload).is_ok()
            });
            let mut proof = false;
            if candidate_seed == seed && payload_digest_matches {
                proof = qualification == "committed_writer";
                if let ("legacy_prepared", Some(seed), Some(digest)) =
                    (qualification, seed.as_deref(), digest)
                {
                    proof = captured_body_tx(
                        tx,
                        agent,
                        incarnation,
                        seed,
                        family,
                        id,
                        digest,
                        &mut verified_captures,
                    )?;
                }
            }
            let mut reason = "v132_restored_proven_historical_ownership";
            if !proof
                && qualification == "legacy_prepared"
                && candidate_seed == seed
                && row.get_ref(7)? == rusqlite::types::ValueRef::Null
            {
                if let (Some(seed), Some(digest), Ok(fingerprint)) =
                    (reclaim_seed, digest, row.get_ref(6)?.as_str())
                {
                    proof = reclaim_proven(tx, agent, seed, family, id, digest, fingerprint)?;
                    reason = RECLAIM_REASON;
                }
            }
            if proof && restore_current_tx(tx, agent, incarnation, family, id, revision)? {
                record_audit_tx(
                    tx,
                    agent,
                    incarnation,
                    family_name,
                    id,
                    revision,
                    "recovered",
                    reason,
                    now,
                )?;
            } else {
                preserve_absence_tx(tx, agent, incarnation, family_name, id, revision)?;
                record_audit_tx(
                    tx,
                    agent,
                    incarnation,
                    family_name,
                    id,
                    revision,
                    "degraded",
                    "v132_unproven_historical_ownership",
                    now,
                )?;
            }
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn captured_body_tx(
    tx: &Transaction<'_>,
    agent: &str,
    incarnation: i64,
    seed: &str,
    family: Family,
    id: &str,
    digest: &str,
    verified_captures: &mut std::collections::BTreeMap<String, bool>,
) -> Result<bool> {
    use holon_storage::episode_continuity::UPGRADE_BOUNDARY_KEY;

    // The eligibility fingerprint must prove these exact bytes, not just
    // existence of a seed or a similarly named record.
    let mut statement = tx.prepare_cached(
        "SELECT c.capture_phase,c.metadata_digest,e.fingerprint_json
         FROM episode_continuity_seeds s
         JOIN runtime_metadata b ON b.key=?6 AND b.value=s.boundary_id
         LEFT JOIN episode_continuity_imports i ON i.seed_id=s.seed_id
         JOIN input_evidence_captures c ON c.seed_id=s.seed_id
         JOIN input_evidence_eligibility e ON e.seed_id=c.seed_id AND e.capture_phase=c.capture_phase
         WHERE s.seed_id=?3 AND s.agent_id=?1 AND s.policy_version=1
           AND ((s.source_kind IN ('upgrade_identity','legacy_identity_import')
                 AND s.identity_incarnation=?2)
             OR (s.source_kind IN ('upgrade_unbound','legacy_state_import')
                 AND s.identity_incarnation IS NULL))
           AND (s.import_required=0 OR i.seed_id IS NOT NULL)
           AND (i.seed_id IS NULL OR (length(i.checkpoint_digest)=64
                AND i.checkpoint_digest NOT GLOB '*[^0-9a-f]*'))
           AND c.policy_version=1
           AND ((c.includes_tails=1 AND c.capture_phase IN ('upgrade','legacy_import'))
             OR (c.includes_tails=0 AND c.capture_phase='first_import' AND i.seed_id IS NOT NULL))
           AND e.family=?4 AND e.record_id=?5",
    )?;
    let mut phases = statement.query(params![
        agent,
        incarnation,
        seed,
        family.as_str(),
        id,
        UPGRADE_BOUNDARY_KEY
    ])?;
    while let Some(row) = phases.next()? {
        let phase = row.get_ref(0)?.as_str()?;
        let expected = row.get_ref(1)?.as_str()?;
        let fingerprint = row.get_ref(2)?.as_str()?;
        let Ok(fingerprint) = serde_json::from_str::<serde_json::Value>(fingerprint) else {
            continue;
        };
        let frozen_digest = fingerprint["frozen_payload_digest"].as_str().or_else(|| {
            fingerprint["content_hash"]
                .as_str()?
                .strip_prefix("sha256:")
        });
        if frozen_digest != Some(digest) {
            continue;
        }
        let valid = match verified_captures.get(phase) {
            Some(valid) => *valid,
            None => {
                let valid = capture_digest_matches_tx(tx, seed, phase, expected)?;
                verified_captures.insert(phase.to_owned(), valid);
                valid
            }
        };
        if valid {
            return Ok(true);
        }
    }
    Ok(false)
}

fn preserve_absence_tx(
    tx: &Transaction<'_>,
    agent: &str,
    incarnation: i64,
    family: &str,
    id: &str,
    revision: i64,
) -> Result<()> {
    tx.prepare_cached(
        "INSERT INTO input_evidence_prune_tombstones
           (agent_id,identity_incarnation,family,record_id,prune_revision)
         VALUES (?1,?2,?3,?4,?5) ON CONFLICT DO NOTHING",
    )?
    .execute(params![agent, incarnation, family, id, revision])?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn record_audit_tx(
    tx: &Transaction<'_>,
    agent: &str,
    incarnation: i64,
    family: &str,
    id: &str,
    revision: i64,
    disposition: &str,
    reason: &str,
    now: DateTime<Utc>,
) -> Result<()> {
    tx.prepare_cached(
        "INSERT INTO input_evidence_ownership_audit
           (agent_id,identity_incarnation,family,record_id,evidence_revision,disposition,reason,observed_at)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8)
         ON CONFLICT(agent_id,identity_incarnation,family,record_id) DO UPDATE SET
           evidence_revision=excluded.evidence_revision,disposition=excluded.disposition,
           reason=excluded.reason,observed_at=excluded.observed_at",
    )?.execute(params![agent, incarnation, family, id, revision, disposition, reason, now.to_rfc3339()])?;
    Ok(())
}

fn upgrade_boundary(tx: &Transaction<'_>) -> Result<Option<String>> {
    Ok(tx
        .query_row(
            "SELECT value FROM runtime_metadata WHERE key=?1",
            [holon_storage::episode_continuity::UPGRADE_BOUNDARY_KEY],
            |r| r.get(0),
        )
        .optional()?)
}

pub(super) fn reclaim_tx(
    tx: &Transaction<'_>,
    progress: &V133Progress,
    pass: &EvidencePass,
) -> Result<()> {
    reclaim_before_shadow_drop_with_query(tx, progress, COLD_RECLAIM_QUERY, pass)
}

fn reclaim_before_shadow_drop_with_query(
    tx: &Transaction<'_>,
    progress: &V133Progress,
    cold_query: &str,
    pass: &EvidencePass,
) -> Result<()> {
    let has_current: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='input_evidence_current')",
        [],
        |row| row.get(0),
    )?;
    if !has_current {
        return Ok(());
    }

    let upgrade_boundary = upgrade_boundary(tx)?;

    progress.phase("reclaim_identities");
    let mut identities = tx.prepare(
        "SELECT agent_id,status,payload_json FROM agent_identities
         WHERE status IN ('active','deleting')",
    )?;
    let mut rows = identities.query([])?;
    let now = Utc::now();
    // Validate lazily, once per write transaction. No cold branch means no
    // dependency on the lookup indexes in that legacy layout.
    let mut cold_indexes_ready = false;
    while let Some(row) = rows.next()? {
        let agent = row.get_ref(0)?.as_str()?;
        let status = row.get_ref(1)?.as_str()?;
        let Ok(identity) =
            serde_json::from_slice::<AgentIdentityRecord>(row.get_ref(2)?.as_bytes()?)
        else {
            continue;
        };
        if identity.agent_id != agent
            || identity.incarnation == 0
            || !matches!(
                (status, &identity.status),
                ("active", AgentRegistryStatus::Active)
                    | ("deleting", AgentRegistryStatus::Deleting)
            )
        {
            continue;
        }
        let incarnation = i64::try_from(identity.incarnation)?;
        let reclaim = ReclaimProgress {
            progress,
            agent_digest: bytes_digest(agent.as_bytes()),
            incarnation,
        };
        reclaim.enter("reclaim_verify_seed", None);
        if let Some(seed) =
            verified_bound_seed_tx(tx, agent, incarnation, upgrade_boundary.as_deref())?
        {
            if !pass.repaired_current {
                reclaim_current_records_tx(tx, agent, incarnation, &seed, now, &reclaim)?;
            }
            reclaim_cold_seed_members_tx(
                tx,
                agent,
                &seed,
                now,
                &reclaim,
                cold_query,
                &mut cold_indexes_ready,
                pass.checks(agent, incarnation, Some(&seed))
                    .is_some_and(|checks| checks.cold_complete),
            )?;
        }
        progress.phase("reclaim_identities");
    }
    Ok(())
}

struct ReclaimProgress<'a> {
    progress: &'a V133Progress,
    agent_digest: String,
    incarnation: i64,
}

impl ReclaimProgress<'_> {
    fn enter(&self, phase: &'static str, family: Option<Family>) {
        self.progress.reclaim(
            phase,
            &self.agent_digest,
            self.incarnation,
            family.map(|family| family.as_str()),
        );
    }

    fn count(&self, processed: u64, reclaimed: u64) {
        // The heartbeat reports last known counts; completion is exact.
        if processed.is_multiple_of(1024) {
            self.progress.counts(processed, reclaimed, false);
        }
    }

    fn finish(&self, processed: u64, reclaimed: u64) {
        self.progress.counts(processed, reclaimed, true);
    }
}

fn verified_bound_seed_tx(
    tx: &Transaction<'_>,
    agent: &str,
    incarnation: i64,
    upgrade_boundary: Option<&str>,
) -> Result<Option<String>> {
    let binding = tx
        .prepare_cached(
            "SELECT b.mode,b.seed_id,s.agent_id,s.identity_incarnation,s.source_kind,
                    s.boundary_id,s.import_required,i.checkpoint_digest
             FROM agent_episode_continuity b
             LEFT JOIN episode_continuity_seeds s ON s.seed_id=b.seed_id AND s.policy_version=1
             LEFT JOIN episode_continuity_imports i ON i.seed_id=s.seed_id
             WHERE b.agent_id=?1 AND b.identity_incarnation=?2 AND b.policy_version=1",
        )?
        .query_row(params![agent, incarnation], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, Option<String>>(2)?,
                row.get::<_, Option<i64>>(3)?,
                row.get::<_, Option<String>>(4)?,
                row.get::<_, Option<String>>(5)?,
                row.get::<_, Option<bool>>(6)?,
                row.get::<_, Option<String>>(7)?,
            ))
        })
        .optional()?;
    let Some((
        mode,
        Some(seed_id),
        Some(seed_agent),
        seed_incarnation,
        Some(source_kind),
        Some(boundary_id),
        Some(import_required),
        import_digest,
    )) = binding
    else {
        return Ok(None);
    };
    if mode != "legacy_adopted"
        || seed_id.is_empty()
        || seed_agent != agent
        || Some(boundary_id.as_str()) != upgrade_boundary
    {
        return Ok(None);
    }
    let owner_ok = match source_kind.as_str() {
        "upgrade_identity" | "legacy_identity_import" => seed_incarnation == Some(incarnation),
        "upgrade_unbound" | "legacy_state_import" => seed_incarnation.is_none(),
        _ => false,
    };
    if !owner_ok {
        return Ok(None);
    }
    if import_required && import_digest.is_none() {
        return Ok(None);
    }
    if let Some(digest) = import_digest {
        if digest.len() != 64
            || !digest
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Ok(None);
        }
    }
    Ok(Some(seed_id))
}

const RECLAIM_REASON: &str = "v133_reclaimed_canonical_ownership_before_shadow_drop";

fn valid_proof(result: Result<()>) -> Result<bool> {
    match result {
        Ok(()) => Ok(true),
        Err(error) if historical_error(&error) => Ok(false),
        Err(error) => Err(error),
    }
}

// The outer capture seal can be stale after v115/v123/v124. Only exact
// membership and canonical bytes under a verified binding can supersede it.
fn reclaim_proven(
    tx: &Transaction<'_>,
    agent: &str,
    seed: &str,
    family: Family,
    id: &str,
    digest: &str,
    fingerprint: &str,
) -> Result<bool> {
    let (eligible, overlay): (bool, bool) = tx
        .prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM input_evidence_eligibility
                        WHERE seed_id=?1 AND family=?2 AND record_id=?3),
                EXISTS(SELECT 1 FROM input_evidence_seed_recovery_current
                        WHERE seed_id=?1 AND family=?2 AND record_id=?3)",
        )?
        .query_row(params![seed, family.as_str(), id], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?;
    let member = if overlay {
        valid_proof(validate_seed_overlay_on(tx, seed, &Key::new(family, id)))?
    } else {
        eligible
    };
    if !member {
        return Ok(false);
    }
    let Ok(frozen) = serde_json::from_str::<Fingerprint>(fingerprint) else {
        return Ok(false);
    };
    valid_proof(validate_canonical(
        tx,
        agent,
        family,
        id,
        &frozen,
        Some(digest),
    ))
}

fn reclaim_current_records_tx(
    tx: &Transaction<'_>,
    agent: &str,
    incarnation: i64,
    seed: &str,
    now: DateTime<Utc>,
    progress: &ReclaimProgress<'_>,
) -> Result<()> {
    for (family, table, key) in TABLES {
        let family_name = family.as_str();
        progress.enter("current_scan", Some(family));
        let mut stmt = tx.prepare(&format!(
            "SELECT c.record_id,c.revision,c.content_digest,c.fingerprint_json,
                    EXISTS(
                        SELECT 1 FROM input_evidence_prune_tombstones p
                        WHERE p.agent_id=?1 AND p.identity_incarnation=?2
                          AND p.family=?3 AND p.record_id=c.record_id
                    ),
                    EXISTS(
                        SELECT 1 FROM input_evidence_ownership_audit a
                        WHERE a.agent_id=?1 AND a.identity_incarnation=?2
                          AND a.family=?3 AND a.record_id=c.record_id
                          AND a.disposition='degraded'
                          AND a.reason='v132_unproven_historical_ownership'
                    )
             FROM input_evidence_current c
             CROSS JOIN {table} r ON r.agent_id=c.agent_id AND r.{key}=c.record_id
             WHERE c.agent_id=?1 AND c.identity_incarnation=?2 AND c.family=?3
               AND c.availability='present' AND c.qualification='legacy_prepared'
               AND c.seed_id=?4 AND typeof(c.revision)='integer' AND c.revision>0
               AND c.record_id<>''
               AND r.identity_incarnation IS NULL
               AND NOT EXISTS (
                   SELECT 1 FROM queue_entries q WHERE c.family='message'
                     AND q.agent_id=c.agent_id AND q.message_id=c.record_id
                     AND q.identity_incarnation=c.identity_incarnation
                     AND q.status IN ('queued','interrupted','dequeued','interjected'))",
        ))?;
        let mut rows = stmt.query(params![agent, incarnation, family_name, seed])?;
        let mut reclaimed = 0;
        let mut scanned = 0;
        while let Some(row) = rows.next()? {
            scanned += 1;
            progress.count(scanned - 1, reclaimed);
            let Ok(id) = row.get::<_, String>(0) else {
                continue;
            };
            let Ok(revision) = row.get::<_, i64>(1) else {
                continue;
            };
            let Ok(digest) = row.get::<_, String>(2) else {
                continue;
            };
            let Ok(fingerprint_raw) = row.get::<_, String>(3) else {
                continue;
            };
            let has_tombstone: bool = row.get(4)?;
            let is_v132_tombstone: bool = row.get(5)?;
            if has_tombstone && !is_v132_tombstone {
                continue;
            }
            if !reclaim_proven(tx, agent, seed, family, &id, &digest, &fingerprint_raw)? {
                continue;
            }
            if restore_current_tx(tx, agent, incarnation, family, &id, revision)? {
                if has_tombstone {
                    tx.prepare_cached(
                        "DELETE FROM input_evidence_prune_tombstones
                         WHERE agent_id=?1 AND identity_incarnation=?2 AND family=?3 AND record_id=?4",
                    )?
                    .execute(params![agent, incarnation, family_name, &id])?;
                }
                record_audit_tx(
                    tx,
                    agent,
                    incarnation,
                    family_name,
                    &id,
                    revision,
                    "recovered",
                    RECLAIM_REASON,
                    now,
                )?;
                reclaimed += 1;
            }
        }
        progress.finish(scanned, reclaimed);
    }
    Ok(())
}

pub(super) const COLD_RECLAIM_QUERY: &str =
    "SELECT m.family,m.record_id,m.fingerprint_json,m.capture_phase,COALESCE(r.revision,1)
     FROM input_evidence_seed_membership m
     LEFT JOIN input_evidence_seed_recovery_current r
        ON r.seed_id=m.seed_id AND r.family=m.family AND r.record_id=m.record_id
     WHERE m.seed_id=?1
       AND NOT EXISTS (
           SELECT 1 FROM main.input_evidence_current c INDEXED BY input_native_known_current
           WHERE c.agent_id=?2 AND c.family=m.family AND c.record_id=m.record_id
       )
       AND NOT EXISTS (
           SELECT 1 FROM main.input_query_birth_members b INDEXED BY input_native_known_birth
           WHERE b.agent_id=?2 AND b.identity_incarnation<>?3
             AND b.family=m.family AND b.record_id=m.record_id
       )
     ORDER BY m.family,m.record_id,m.capture_phase";

fn ensure_cold_reclaim_indexes_tx(tx: &Transaction<'_>, progress: &V133Progress) -> Result<()> {
    for (index, table, birth) in [
        (
            "input_native_known_current",
            "input_evidence_current",
            false,
        ),
        (
            "input_native_known_birth",
            "input_query_birth_members",
            true,
        ),
    ] {
        progress.object("cold_check_index", index);
        ensure_cold_reclaim_index_tx(tx, progress, index, table, birth)
            .with_context(|| format!("v133 cold reclaim index {index} on {table}"))?;
    }
    Ok(())
}

fn ensure_cold_reclaim_index_tx(
    tx: &Transaction<'_>,
    progress: &V133Progress,
    index: &'static str,
    table: &'static str,
    birth: bool,
) -> Result<()> {
    let owner: Option<(String, String)> = tx
        .query_row(
            "SELECT type,tbl_name FROM main.sqlite_schema
             WHERE name=?1 COLLATE NOCASE AND type IN ('index','table','view')",
            [index],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    if let Some((kind, owner)) = owner {
        ensure!(
            kind == "index" && owner == table,
            V133IndexValidationError::WrongIndexTarget
        );
        let expected_index: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_index_list(?1,'main')
             WHERE name=?2 COLLATE NOCASE AND origin='c' AND partial=0 AND \"unique\"=0)
             AND (SELECT count(*) FROM pragma_index_xinfo(?2,'main') WHERE key=1)=2
             AND (SELECT count(*) FROM pragma_index_xinfo(?2,'main')
                  WHERE key=1 AND desc=0 AND coll='BINARY'
                    AND ((seqno=0 AND name='family') OR (seqno=1 AND name='record_id')))=2",
            params![table, index],
            |row| row.get(0),
        )?;
        ensure!(expected_index, V133IndexValidationError::WrongIndexKey);
        return Ok(());
    }
    let expected_columns: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM main.sqlite_schema WHERE name=?1 AND type='table')
         AND (SELECT count(*) FROM pragma_table_info(?1,'main')
              WHERE name IN ('family','record_id','agent_id') AND type='TEXT' COLLATE NOCASE)=3
         AND (NOT ?2 OR EXISTS(SELECT 1 FROM pragma_table_info(?1,'main')
              WHERE name='identity_incarnation' AND type='INTEGER' COLLATE NOCASE))",
        params![table, birth],
        |row| row.get(0),
    )?;
    ensure!(
        expected_columns,
        V133IndexValidationError::MissingTargetColumns
    );
    progress.object("cold_create_index", index);
    // Restore the released definition, not an additional migration-only index.
    tx.execute(
        &format!("CREATE INDEX main.{index} ON {table}(family,record_id)"),
        [],
    )?;
    let binary_columns: bool = tx.query_row(
        "SELECT count(*)=2 FROM pragma_index_xinfo(?1,'main')
         WHERE key=1 AND coll='BINARY'",
        [index],
        |row| row.get(0),
    )?;
    ensure!(
        binary_columns,
        V133IndexValidationError::WrongTargetCollation
    );
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn reclaim_cold_seed_members_tx(
    tx: &Transaction<'_>,
    agent: &str,
    seed: &str,
    now: DateTime<Utc>,
    progress: &ReclaimProgress<'_>,
    cold_query: &str,
    indexes_ready: &mut bool,
    already_bound: bool,
) -> Result<()> {
    let has_membership_view: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='view' AND name='input_evidence_seed_membership')",
        [],
        |row| row.get(0),
    )?;
    if !has_membership_view {
        return Ok(());
    }
    if !*indexes_ready {
        ensure_cold_reclaim_indexes_tx(tx, progress.progress)?;
        *indexes_ready = true;
    }
    if already_bound {
        return Ok(());
    }
    let incarnation = progress.incarnation;
    // The query may scan/sort before yielding any family; do not guess one.
    progress.enter("cold_scan", None);
    let mut stmt = tx.prepare_cached(cold_query)?;
    let mut rows = stmt.query(params![seed, agent, incarnation])?;
    // The cursor reads only immutable shadow tables. Canonical updates
    // and audit writes cannot change membership or the selected order.
    let mut applying = None;
    let mut processed = 0;
    let mut reclaimed = 0;
    while let Some(row) = rows.next()? {
        let Ok(family_raw) = row.get::<_, String>(0) else {
            continue;
        };
        let Ok(family) = Family::from_str(&family_raw) else {
            continue;
        };
        if applying != Some(family) {
            if applying.is_some() {
                progress.finish(processed, reclaimed);
            }
            applying = Some(family);
            progress.enter("cold_apply", applying);
            processed = 0;
            reclaimed = 0;
        }
        progress.count(processed, reclaimed);
        processed += 1;
        let Ok(id) = row.get::<_, String>(1) else {
            continue;
        };
        let Ok(fingerprint_raw) = row.get::<_, String>(2) else {
            continue;
        };
        let Ok(phase) = row.get::<_, String>(3) else {
            continue;
        };
        let Ok(revision) = row.get::<_, i64>(4) else {
            continue;
        };
        if id.is_empty() || revision <= 0 {
            continue;
        }
        let phase_ok = if phase == "startup_recovery" {
            valid_proof(validate_seed_overlay_on(tx, seed, &Key::new(family, &id)))?
        } else {
            matches!(phase.as_str(), "upgrade" | "legacy_import" | "first_import")
        };
        if !phase_ok {
            continue;
        }
        let Ok(frozen) = serde_json::from_str::<Fingerprint>(&fingerprint_raw) else {
            continue;
        };
        if !valid_proof(validate_canonical(tx, agent, family, &id, &frozen, None))? {
            continue;
        }
        let (_, table, key) = TABLES[family as usize];
        let family_name = family.as_str();
        let changed = tx
            .prepare_cached(&format!(
                "UPDATE {table}
                 SET identity_incarnation=?2,
                     input_evidence_revision=?4,
                     input_evidence_birth_seq=(
                         SELECT b.birth_seq FROM input_query_birth_members b
                         JOIN input_query_birth_cursors c USING(agent_id,identity_incarnation)
                         WHERE b.agent_id=?1 AND b.identity_incarnation=?2 AND b.family=?5
                           AND b.record_id=?3 AND b.birth_seq>0 AND b.birth_seq<=c.high_water)
                 WHERE agent_id=?1 AND {key}=?3 AND identity_incarnation IS NULL
                   AND NOT EXISTS (
                       SELECT 1 FROM input_evidence_prune_tombstones p
                       WHERE p.agent_id=?1 AND p.identity_incarnation=?2
                         AND p.family=?5 AND p.record_id=?3
                   )",
            ))?
            .execute(params![agent, incarnation, &id, revision, family_name])?;
        if changed == 1 {
            record_audit_tx(
                tx,
                agent,
                incarnation,
                family_name,
                &id,
                revision,
                "recovered",
                "v133_reclaimed_cold_seed_ownership_before_shadow_drop",
                now,
            )?;
            reclaimed += 1;
        }
    }
    if applying.is_some() {
        progress.finish(processed, reclaimed);
    }
    Ok(())
}

#[cfg(all(test, holon_lib_test_shard = "b"))]
#[path = "input_evidence_ownership_repair/tests.rs"]
mod tests;

#[cfg(all(test, holon_lib_test_shard = "b"))]
#[path = "input_evidence_ownership_repair/v133_tests.rs"]
mod v133_tests;
