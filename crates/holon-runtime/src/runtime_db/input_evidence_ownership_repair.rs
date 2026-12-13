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
mod tests {
    use super::*;
    use anyhow::Context;
    use std::{
        sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        },
        time::Duration,
    };

    use crate::{
        config::AppConfig,
        domain::execution_protocol::ExecutionAttemptState,
        host::RuntimeHost,
        provider::{AgentProvider, ProviderTurnRequest, ProviderTurnResponse, StubProvider},
        runtime::tests::support::claim_before_start,
        runtime_db::{
            evidence::{append_message_tx, upsert_agent_identity_tx, upsert_agent_state_tx},
            migrations::{
                apply_migration, current_schema_version, ensure_migration_table, MIGRATIONS,
            },
            repositories::upsert_queue_entry_tx,
        },
        startup::StartupObservation,
        types::{
            AgentKind, AgentOwnership, AgentProfilePreset, AgentState, AgentVisibility,
            AuthorityClass, MessageBody, MessageEnvelope, MessageKind, MessageOrigin, Priority,
            QueueEntryRecord, QueueEntryStatus,
        },
    };

    pub(super) fn migrate_through(db: &mut rusqlite::Connection, version: i64) -> Result<()> {
        let current = current_schema_version(db)?;
        for migration in MIGRATIONS
            .iter()
            .filter(|m| m.version > current && m.version <= version)
        {
            apply_migration(db, migration)?;
        }
        assert_eq!(current_schema_version(db)?, version);
        Ok(())
    }

    fn start_v129_fixture(db: &mut rusqlite::Connection) -> Result<()> {
        db.execute_batch("PRAGMA foreign_keys=ON")?;
        ensure_migration_table(db)?;
        migrate_through(db, 129)
    }

    #[test]
    fn repairs_skipped_v130_candidate_without_claiming_retained_body() -> Result<()> {
        let mut db = rusqlite::Connection::open_in_memory()?;
        start_v129_fixture(&mut db)?;
        let tx = db.transaction()?;
        let identity = AgentIdentityRecord::new(
            "repair-agent",
            AgentKind::Named,
            AgentVisibility::Public,
            AgentOwnership::SelfOwned,
            AgentProfilePreset::PublicNamed,
            None,
            None,
        );
        upsert_agent_identity_tx(&tx, &identity)?;
        tx.execute(
            "INSERT OR IGNORE INTO agent_episode_continuity
             (agent_id,identity_incarnation,policy_version,mode,seed_id,bound_at)
             VALUES ('repair-agent',?1,1,'fresh_empty',NULL,'2026-01-01T00:00:00Z')",
            [identity.incarnation],
        )?;
        tx.execute(
            "INSERT INTO messages(evidence_id,agent_id,created_at,kind,payload_json)
             VALUES ('skipped','repair-agent','2026-01-01T00:00:00Z','operator','{}')",
            [],
        )?;
        for incarnation in [identity.incarnation, identity.incarnation + 1] {
            tx.execute(
                "INSERT INTO input_evidence_current
                 (agent_id,identity_incarnation,family,record_id,revision,fingerprint_json,
                  availability,qualification)
                 VALUES ('repair-agent',?1,'message','skipped',7,'{}','present','legacy_prepared')",
                [incarnation],
            )?;
        }
        let (proven, inserted) = append_message_tx(
            &tx,
            &MessageEnvelope::new(
                &identity.agent_id,
                MessageKind::OperatorPrompt,
                MessageOrigin::Operator {
                    actor_id: None,
                    actor_display_name: None,
                },
                AuthorityClass::OperatorInstruction,
                Priority::Normal,
                MessageBody::Text {
                    text: "historical committed writer".into(),
                },
            ),
        )?;
        assert!(inserted);
        let payload: String = tx.query_row(
            "SELECT payload_json FROM messages WHERE agent_id=?1 AND evidence_id=?2",
            params![identity.agent_id, proven.id],
            |row| row.get(0),
        )?;
        tx.execute(
            "INSERT INTO input_evidence_current
               (agent_id,identity_incarnation,family,record_id,revision,content_digest,
                fingerprint_json,availability,qualification)
             VALUES ('repair-agent',?1,'message',?2,8,?3,'{}','present','committed_writer')",
            params![
                identity.incarnation,
                proven.id,
                bytes_digest(payload.as_bytes())
            ],
        )?;
        tx.commit()?;
        for migration in MIGRATIONS
            .iter()
            .filter(|m| (130..=132).contains(&m.version))
        {
            apply_migration(&mut db, migration)?;
            let count: i64 = db.query_row(
                "SELECT COUNT(*) FROM input_evidence_prune_tombstones WHERE record_id='skipped'",
                [],
                |row| row.get(0),
            )?;
            assert_eq!(count, i64::from(migration.version == 132));
            let owner: Option<u64> = db.query_row(
                "SELECT identity_incarnation FROM messages WHERE evidence_id=?1",
                [&proven.id],
                |row| row.get(0),
            )?;
            assert_eq!(
                owner,
                (migration.version == 132).then_some(identity.incarnation)
            );
        }
        assert_eq!(current_schema_version(&db)?, 132);
        let tx = db.transaction()?;
        repair_tx(&tx, &mut EvidencePass::default())?;
        let evidence: (u64, i64, String, String, Option<i64>) = tx.query_row(
            "SELECT p.identity_incarnation,p.prune_revision,a.disposition,a.reason,
                    m.identity_incarnation
             FROM input_evidence_prune_tombstones p
             JOIN input_evidence_ownership_audit a USING (agent_id,identity_incarnation,family,record_id)
             JOIN messages m ON m.agent_id=p.agent_id AND m.evidence_id=p.record_id
             WHERE p.record_id='skipped'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )?;
        assert_eq!(
            evidence,
            (
                identity.incarnation,
                7,
                "degraded".into(),
                "v132_unproven_historical_ownership".into(),
                None
            )
        );
        let recovered: (i64, String, String, i64) = tx.query_row(
            "SELECT m.input_evidence_revision,a.disposition,a.reason,
                    (SELECT COUNT(*) FROM input_evidence_prune_tombstones p
                       WHERE p.agent_id=m.agent_id AND p.record_id=m.evidence_id)
             FROM messages m JOIN input_evidence_ownership_audit a
               ON a.agent_id=m.agent_id AND a.identity_incarnation=m.identity_incarnation
               AND a.family='message' AND a.record_id=m.evidence_id
             WHERE m.evidence_id=?1",
            [&proven.id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )?;
        assert_eq!(
            recovered,
            (
                8,
                "recovered".into(),
                "v132_restored_proven_historical_ownership".into(),
                0
            )
        );
        tx.commit()?;
        Ok(())
    }

    #[test]
    fn restores_only_verified_birth_for_legacy_queue_message() -> Result<()> {
        for (birth, another_incarnation, expected) in [
            (Some(7), false, Some(7)),
            (Some(0), false, None),
            (Some(9), false, None),
            (Some(7), true, None),
            (None, false, None),
        ] {
            let home = tempfile::tempdir()?;
            let config = hermetic_app_config(&home)?;
            let message = seed_legacy_startup_queue(&config, 130)?;
            let mut db = rusqlite::Connection::open(config.runtime_db_path())?;
            let incarnation: i64 = db.query_row(
                "SELECT identity_incarnation FROM queue_entries WHERE message_id=?1",
                [&message.id],
                |row| row.get(0),
            )?;
            db.execute(
                "INSERT INTO input_query_birth_cursors VALUES (?1,?2,8), (?1,?3,8)",
                params![message.agent_id, incarnation, incarnation + 1],
            )?;
            if let Some(birth) = birth {
                db.execute(
                    "INSERT INTO input_query_birth_members VALUES (?1,?2,'message',?3,?4)",
                    params![
                        message.agent_id,
                        incarnation + i64::from(another_incarnation),
                        message.id,
                        birth
                    ],
                )?;
            }
            migrate_through(&mut db, 132)?;
            let (owner, seq): (i64, Option<i64>) = db.query_row(
                "SELECT identity_incarnation,input_evidence_birth_seq
                 FROM messages WHERE agent_id=?1 AND evidence_id=?2",
                params![message.agent_id, message.id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            assert_eq!(owner, incarnation);
            assert_eq!(
                seq, expected,
                "birth={birth:?}, other={another_incarnation}"
            );
            let cursor: i64 = db.query_row(
                "SELECT high_water FROM input_query_birth_cursors
                 WHERE agent_id=?1 AND identity_incarnation=?2",
                params![message.agent_id, incarnation],
                |row| row.get(0),
            )?;
            assert_eq!(cursor, 8);
        }
        Ok(())
    }

    #[test]
    fn verifies_inherited_first_import_seal_before_restoring_history() -> Result<()> {
        use holon_storage::episode_continuity::UPGRADE_BOUNDARY_KEY;

        for tamper in [None, Some("source"), Some("work"), Some("body")] {
            let mut db = rusqlite::Connection::open_in_memory()?;
            start_v129_fixture(&mut db)?;
            migrate_through(&mut db, 130)?;
            let tx = db.transaction()?;
            let identity = AgentIdentityRecord::new(
                "first-import-agent",
                AgentKind::Named,
                AgentVisibility::Public,
                AgentOwnership::SelfOwned,
                AgentProfilePreset::PublicNamed,
                None,
                None,
            );
            upsert_agent_identity_tx(&tx, &identity)?;
            let (message, inserted) = append_message_tx(
                &tx,
                &MessageEnvelope::new(
                    &identity.agent_id,
                    MessageKind::OperatorPrompt,
                    MessageOrigin::Operator {
                        actor_id: None,
                        actor_display_name: None,
                    },
                    AuthorityClass::OperatorInstruction,
                    Priority::Normal,
                    MessageBody::Text {
                        text: "legacy body".into(),
                    },
                ),
            )?;
            assert!(inserted);
            let payload: String = tx.query_row(
                "SELECT payload_json FROM messages WHERE evidence_id=?1",
                [&message.id],
                |row| row.get(0),
            )?;
            let digest = bytes_digest(payload.as_bytes());
            let fingerprint = serde_json::json!({"frozen_payload_digest": digest}).to_string();
            let source_hash = bytes_digest(b"frozen source observation");
            let sources = bytes_digest(&serde_json::to_vec(&[(&message.id, &source_hash)])?);
            let work = bytes_digest(&serde_json::to_vec(&[("work-root", "present")])?);
            let members = [(
                Key::new(Family::Message, &message.id),
                &fingerprint,
                None::<String>,
            )];
            let seal = bytes_digest(&serde_json::to_vec(&(members, sources, work))?);

            assert_eq!(
                tx.execute(
                    "INSERT INTO episode_continuity_seeds
                   (seed_id,agent_id,policy_version,boundary_id,identity_incarnation,source_kind,
                    roots_json,candidate_payloads_json,import_required,captured_at)
                 SELECT 'test-seed',?1,1,value,NULL,'upgrade_unbound','{}','{}',1,'2026-01-01'
                 FROM runtime_metadata WHERE key=?2",
                    params![identity.agent_id, UPGRADE_BOUNDARY_KEY],
                )?,
                1
            );
            assert_eq!(
                tx.execute(
                    "UPDATE agent_episode_continuity
                     SET mode='legacy_adopted',seed_id='test-seed'
                     WHERE agent_id=?1 AND identity_incarnation=?2 AND policy_version=1",
                    params![identity.agent_id, identity.incarnation],
                )?,
                1
            );
            tx.execute(
                "INSERT INTO episode_continuity_imports
                 VALUES ('test-seed',?1,'{\"work_item_ids\":[\"work-root\"]}','2026-01-01')",
                [bytes_digest(b"checkpoint")],
            )?;
            tx.execute(
                "INSERT INTO input_evidence_captures VALUES ('test-seed','first_import',1,0,?1)",
                [seal],
            )?;
            tx.execute(
                "INSERT INTO input_evidence_eligibility
                 VALUES ('test-seed','first_import','message',?1,?2,1)",
                params![message.id, fingerprint],
            )?;
            tx.execute(
                "INSERT INTO input_evidence_execution_seed_sources
                 VALUES ('test-seed','upgrade',?1,'{}',?2),
                        ('test-seed','upgrade','unselected-message','{}','unselected')",
                params![
                    message.id,
                    if tamper == Some("source") {
                        "changed"
                    } else {
                        &source_hash
                    }
                ],
            )?;
            tx.execute(
                "INSERT INTO input_evidence_execution_seed_work
                 VALUES ('test-seed','work-root','upgrade',?1),
                        ('test-seed','unselected-work','upgrade','absent')",
                [if tamper == Some("work") {
                    "absent"
                } else {
                    "present"
                }],
            )?;
            tx.execute(
                "INSERT INTO input_evidence_current
                 (agent_id,identity_incarnation,family,record_id,revision,content_digest,
                  fingerprint_json,availability,qualification,seed_id)
                 VALUES (?1,?2,'message',?3,7,?4,?5,'present','legacy_prepared','test-seed')",
                params![
                    identity.agent_id,
                    identity.incarnation,
                    message.id,
                    digest,
                    fingerprint
                ],
            )?;
            if tamper == Some("body") {
                tx.execute(
                    "UPDATE messages SET payload_json='{}' WHERE evidence_id=?1",
                    [&message.id],
                )?;
            }
            tx.commit()?;

            migrate_through(&mut db, 132)?;
            let (owner, tombstones): (Option<u64>, i64) = db.query_row(
                "SELECT identity_incarnation,
                    (SELECT COUNT(*) FROM input_evidence_prune_tombstones p
                       WHERE p.agent_id=messages.agent_id AND p.identity_incarnation=?3
                         AND p.family='message' AND p.record_id=messages.evidence_id)
                 FROM messages WHERE agent_id=?1 AND evidence_id=?2",
                params![identity.agent_id, message.id, identity.incarnation],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            assert_eq!(
                (owner, tombstones),
                (
                    tamper.is_none().then_some(identity.incarnation),
                    i64::from(tamper.is_some())
                ),
                "tamper={tamper:?}",
            );
        }
        Ok(())
    }

    #[test]
    fn quarantines_consumed_missing_and_corrupt_legacy_queue_inputs() -> Result<()> {
        for defect in ["consumed", "missing", "corrupt"] {
            let home = tempfile::tempdir()?;
            let config = hermetic_app_config(&home)?;
            let message = seed_legacy_startup_queue(&config, 130)?;
            let mut db = rusqlite::Connection::open(config.runtime_db_path())?;
            match defect {
                "consumed" => {
                    let tx = db.transaction()?;
                    let mut turn = crate::types::TurnRecord::new(&message.agent_id, "old-turn", 1);
                    turn.input_message_ids.push(message.id.clone());
                    crate::runtime_db::repositories::upsert_turn_record_tx(&tx, &turn)?;
                    tx.commit()?;
                }
                "missing" => {
                    db.execute("DELETE FROM messages WHERE evidence_id=?1", [&message.id])?;
                }
                "corrupt" => {
                    db.execute(
                        "UPDATE messages SET payload_json='{}' WHERE evidence_id=?1",
                        [&message.id],
                    )?;
                }
                _ => unreachable!(),
            }
            migrate_through(&mut db, 132)?;
            let tx = db.transaction()?;
            repair_tx(&tx, &mut EvidencePass::default())?;
            let (status, payload, prune, disposition, reason): (
                String,
                String,
                i64,
                String,
                String,
            ) = tx
                .query_row(
                    "SELECT q.status,q.payload_json,p.prune_revision,a.disposition,a.reason
                     FROM queue_entries q JOIN input_evidence_prune_tombstones p
                       ON p.agent_id=q.agent_id AND p.identity_incarnation=q.identity_incarnation
                       AND p.family='message' AND p.record_id=q.message_id
                     JOIN input_evidence_ownership_audit a
                       ON a.agent_id=p.agent_id AND a.identity_incarnation=p.identity_incarnation
                       AND a.family=p.family AND a.record_id=p.record_id
                     WHERE q.message_id=?1",
                    [&message.id],
                    |row| {
                        Ok((
                            row.get(0)?,
                            row.get(1)?,
                            row.get(2)?,
                            row.get(3)?,
                            row.get(4)?,
                        ))
                    },
                )
                .with_context(|| format!("locate quarantine and audit for {defect} body"))?;
            assert_eq!(status, "quarantined", "{defect}");
            assert_eq!(
                serde_json::from_str::<QueueEntryRecord>(&payload)?.status,
                QueueEntryStatus::Quarantined
            );
            assert_eq!(prune, 7);
            assert_eq!(disposition, "degraded");
            let suffix = if defect == "consumed" {
                "consumed"
            } else {
                "invalid"
            };
            assert_eq!(reason, format!("v132_quarantined_{suffix}_queue_message"));
            tx.commit()?;
        }
        Ok(())
    }

    #[test]
    fn queue_repair_visits_all_pages_while_changing_status() -> Result<()> {
        let home = tempfile::tempdir()?;
        let config = hermetic_app_config(&home)?;
        let message = seed_legacy_startup_queue(&config, 130)?;
        let mut db = rusqlite::Connection::open(config.runtime_db_path())?;
        let tx = db.transaction()?;
        for i in 0..151 {
            let entry = QueueEntryRecord {
                agent_id: message.agent_id.clone(),
                message_id: format!("missing-{i}"),
                priority: message.priority.clone(),
                status: QueueEntryStatus::Queued,
                created_at: message.created_at,
                updated_at: message.created_at,
            };
            assert!(upsert_queue_entry_tx(&tx, &entry)?);
        }
        tx.execute(
            "UPDATE queue_entries SET identity_incarnation=1,current_read_revision=1
                     WHERE identity_incarnation IS NULL",
            [],
        )?;
        tx.commit()?;
        migrate_through(&mut db, 132)?;
        let quarantined: i64 = db.query_row(
            "SELECT count(*) FROM queue_entries WHERE status='quarantined' AND message_id LIKE 'missing-%'",
            [], |r| r.get(0))?;
        assert_eq!(quarantined, 151);
        let revision: i64 = db.query_row(
            "SELECT input_evidence_revision FROM messages WHERE evidence_id=?1",
            [&message.id],
            |r| r.get(0),
        )?;
        assert_eq!(revision, 7);
        Ok(())
    }

    struct CountingProvider(Arc<AtomicUsize>);

    #[async_trait::async_trait]
    impl AgentProvider for CountingProvider {
        async fn complete_turn(
            &self,
            request: ProviderTurnRequest,
        ) -> Result<ProviderTurnResponse> {
            self.0.fetch_add(1, Ordering::SeqCst);
            StubProvider::new("fixture reply")
                .complete_turn(request)
                .await
        }
    }

    /// CI hosts have no ambient provider credentials, so an empty config home
    /// fails model resolution. Pin an explicit default model like the cold
    /// start tests to keep the load hermetic.
    fn hermetic_app_config(home: &tempfile::TempDir) -> Result<AppConfig> {
        std::fs::write(
            home.path().join("config.json"),
            r#"{"model":{"default":"openai/gpt-5.4"}}"#,
        )?;
        Ok(AppConfig::load_with_home(Some(home.path().to_path_buf()))?)
    }

    /// Seed through the actual v129 writers and migration chain. The frozen
    /// metadata disagrees with the canonical metadata, but the bytes are
    /// identical: v130 must leave a scoped tombstone, not bind the body.
    fn seed_legacy_startup_queue(config: &AppConfig, version: i64) -> Result<MessageEnvelope> {
        use holon_storage::episode_continuity::bytes_digest;

        let path = config.runtime_db_path();
        std::fs::create_dir_all(path.parent().expect("runtime db directory"))?;
        let mut db = rusqlite::Connection::open(path)?;
        start_v129_fixture(&mut db)?;
        let tx = db.transaction()?;
        let identity = AgentIdentityRecord::new(
            "older-queue-owner",
            AgentKind::Named,
            AgentVisibility::Public,
            AgentOwnership::SelfOwned,
            AgentProfilePreset::PublicNamed,
            None,
            None,
        );
        upsert_agent_identity_tx(&tx, &identity)?;
        upsert_agent_state_tx(&tx, &AgentState::new(&identity.agent_id))?;
        tx.execute(
            "INSERT OR IGNORE INTO agent_episode_continuity
             (agent_id,identity_incarnation,policy_version,mode,seed_id,bound_at)
             VALUES (?1,?2,1,'fresh_empty',NULL,'2026-01-01T00:00:00Z')",
            params![identity.agent_id, identity.incarnation],
        )?;
        let mut message = MessageEnvelope::new(
            &identity.agent_id,
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: None,
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: "pending across upgrade".into(),
            },
        );
        message.turn_id = Some(crate::ids::turn_id());
        let (message, inserted) = append_message_tx(&tx, &message)?;
        assert!(inserted);
        assert!(upsert_queue_entry_tx(
            &tx,
            &QueueEntryRecord {
                agent_id: message.agent_id.clone(),
                message_id: message.id.clone(),
                priority: message.priority.clone(),
                status: QueueEntryStatus::Queued,
                created_at: message.created_at,
                updated_at: message.created_at,
            }
        )?);
        // The repository upsert only writes the business row. At the v129
        // cutoff a committed queue write already has its CurrentRead stamp.
        // Model that pre-existing ownership without touching Message ownership.
        assert_eq!(
            tx.execute(
                "UPDATE queue_entries SET identity_incarnation=?2,current_read_revision=1
                 WHERE message_id=?1 AND identity_incarnation IS NULL",
                params![message.id, identity.incarnation],
            )?,
            1,
        );
        let (payload, hash): (String, Option<String>) = tx.query_row(
            "SELECT payload_json,content_hash FROM messages WHERE agent_id=?1 AND evidence_id=?2",
            params![message.agent_id, message.id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let fingerprint = serde_json::json!({
            "content_hash": hash,
            "sequence": message.message_seq,
            "created_at": "2025-01-01T00:00:00Z",
            "revision_marker": "canonical_body",
            "payload_bytes": payload.len(),
        });
        tx.execute(
            "INSERT INTO input_evidence_current
             (agent_id,identity_incarnation,family,record_id,revision,content_digest,
              fingerprint_json,availability,qualification)
             VALUES (?1,?2,'message',?3,7,?4,?5,'present','committed_writer')",
            params![
                identity.agent_id,
                identity.incarnation,
                message.id,
                bytes_digest(payload.as_bytes()),
                fingerprint.to_string(),
            ],
        )?;
        tx.commit()?;
        migrate_through(&mut db, version)?;
        if version == 130 {
            let revision: i64 = db.query_row(
                "SELECT prune_revision FROM input_evidence_prune_tombstones
                 WHERE agent_id=?1 AND identity_incarnation=?2 AND family='message' AND record_id=?3",
                params![identity.agent_id, identity.incarnation, message.id],
                |r| r.get(0),
            )?;
            assert_eq!(revision, 7);
        }
        Ok(message)
    }

    #[tokio::test]
    async fn cold_start_delivers_pruned_pending_input_once_from_129() -> Result<()> {
        assert_cold_start_delivers_pruned_pending_input_once(129, false).await
    }

    #[tokio::test]
    async fn cold_start_delivers_pruned_pending_input_once_from_130() -> Result<()> {
        assert_cold_start_delivers_pruned_pending_input_once(130, false).await
    }

    #[tokio::test]
    async fn cold_start_recovers_claim_only_input_once_from_129() -> Result<()> {
        assert_cold_start_delivers_pruned_pending_input_once(129, true).await
    }

    #[tokio::test]
    async fn cold_start_recovers_claim_only_input_once_from_130() -> Result<()> {
        assert_cold_start_delivers_pruned_pending_input_once(130, true).await
    }

    async fn assert_cold_start_delivers_pruned_pending_input_once(
        version: i64,
        claim_before_restart: bool,
    ) -> Result<()> {
        let home = tempfile::tempdir()?;
        std::fs::write(
            home.path().join("config.json"),
            r#"{"model":{"default":"openai/gpt-5.4"}}"#,
        )?;
        let mut config = AppConfig::load_with_home(Some(home.path().to_path_buf()))?;
        config.user_home_dir = Some(home.path().to_path_buf());
        let message = seed_legacy_startup_queue(&config, version)?;
        let calls = Arc::new(AtomicUsize::new(0));
        let open = || {
            RuntimeHost::new_with_provider(
                config.clone(),
                Arc::new(CountingProvider(calls.clone())),
            )
        };
        let host = open()?;
        let read_queue = |host: &RuntimeHost| {
            host.runtime_db().with_read(|db| {
                    Ok(db.query_row(
                        "SELECT q.status,m.input_evidence_revision
                         FROM queue_entries q JOIN messages m
                           ON m.agent_id=q.agent_id AND m.evidence_id=q.message_id
                           AND m.identity_incarnation=q.identity_incarnation
                         WHERE q.agent_id=?1 AND q.message_id=?2
                           AND NOT EXISTS (SELECT 1 FROM input_evidence_prune_tombstones p
                             WHERE p.agent_id=q.agent_id AND p.identity_incarnation=q.identity_incarnation
                               AND p.family='message' AND p.record_id=q.message_id)",
                        params![message.agent_id, message.id],
                        |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)),
                    )?)
                })
        };
        let source_turn = message
            .turn_id
            .as_deref()
            .context("missing source turn ID")?;
        let read_execution = |host: &RuntimeHost| {
            host.runtime_db()
                .transitions()
                .load_execution_protocol_state_if_initialized(&message.agent_id)?
                .context("missing execution protocol state")
        };
        let predecessor = if claim_before_restart {
            let observation = StartupObservation::new();
            let (_, dispatch) = host
                .recover_startup_deferred_observed(&observation)
                .await
                .context("recover startup before the Claim-only cutoff")?;
            assert_eq!(read_queue(&host)?, ("queued".into(), 7));
            let runtime = host
                .try_get_loaded_runtime(&message.agent_id)
                .await
                .context("startup did not activate queue owner")?;
            claim_before_start(&runtime, &message.id).await?;
            assert_eq!(read_queue(&host)?, ("dequeued".into(), 7));
            assert!(runtime.storage().read_turn_by_id(source_turn)?.is_none());
            let execution = read_execution(&host)?;
            let (attempt_id, attempt) = execution
                .attempts
                .iter()
                .find(|(_, attempt)| {
                    attempt.source_message_id.as_deref() == Some(message.id.as_str())
                })
                .context("Claim did not persist an Attempt")?;
            assert_eq!(attempt.state, ExecutionAttemptState::Open);
            assert_eq!(calls.load(Ordering::SeqCst), 0);
            drop(runtime);
            drop(dispatch); // Abort the gate; never let this instance start the Turn.
            host.shutdown().await?;
            assert_eq!(read_queue(&host)?, ("dequeued".into(), 7));
            assert_eq!(
                read_execution(&host)?.attempts[attempt_id].state,
                ExecutionAttemptState::Open
            );
            Some(attempt_id.clone())
        } else {
            None
        };
        let host = if claim_before_restart {
            drop(host);
            open()?
        } else {
            host
        };
        let observation = StartupObservation::new();
        let (_, dispatch) = host
            .recover_startup_deferred_observed(&observation)
            .await
            .context("recover startup before releasing dispatch")?;
        host.prepare_default_runtime_for_serve_observed(&observation)
            .await?;
        let expected = if claim_before_restart {
            "interrupted"
        } else {
            "queued"
        };
        assert_eq!(read_queue(&host)?, (expected.into(), 7));
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        dispatch.release();
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                match read_queue(&host)?.0.as_str() {
                    "processed" => return Ok::<(), anyhow::Error>(()),
                    "queued" | "dequeued" | "interrupted" => {
                        tokio::time::sleep(Duration::from_millis(20)).await
                    }
                    unexpected => anyhow::bail!("v{version} input settled as {unexpected}"),
                }
            }
        })
        .await
        .with_context(|| {
            format!(
                "v{version} input did not reach processed after dispatch (queue: {:?}, provider calls: {})",
                read_queue(&host).map(|row| row.0),
                calls.load(Ordering::SeqCst),
            )
        })??;
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        if let Some(predecessor) = predecessor {
            let execution = read_execution(&host)?;
            let old = &execution.attempts[&predecessor];
            assert_eq!(old.state, ExecutionAttemptState::Interrupted);
            let successor = execution
                .attempts
                .values()
                .find(|attempt| {
                    attempt.recovery_of_attempt_id.as_deref() == Some(predecessor.as_str())
                })
                .context("native recovery did not link its successor to the original Claim")?;
            assert_eq!(
                successor.source_message_id.as_deref(),
                Some(message.id.as_str())
            );
            let runtime = host
                .try_get_loaded_runtime(&message.agent_id)
                .await
                .context("recovered runtime disappeared")?;
            assert!(runtime.storage().read_turn_by_id(source_turn)?.is_none());
        }
        // Native execution refreshes the Message revision as it binds the
        // conversation input. Cold startup must preserve that settled revision.
        let settled = read_queue(&host)?;
        assert_eq!(settled.0, "processed");
        assert!(settled.1 >= 7);
        host.shutdown().await?;
        drop(host);

        let host = open()?;
        let observation = StartupObservation::new();
        let (_, dispatch) = host.recover_startup_deferred_observed(&observation).await?;
        host.prepare_default_runtime_for_serve_observed(&observation)
            .await?;
        assert_eq!(read_queue(&host)?, settled);
        assert!(!host
            .runtime_db()
            .queue_entries()
            .recovery_candidate_agent_ids()?
            .contains(&message.agent_id));
        dispatch.release();
        host.shutdown().await?;
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        Ok(())
    }

    pub(super) fn seed_v129_stale_seal_fixture(
        db: &mut rusqlite::Connection,
    ) -> Result<AgentIdentityRecord> {
        use crate::types::{BriefKind, BriefRecord};
        use holon_storage::episode_continuity::{bytes_digest, UPGRADE_BOUNDARY_KEY};

        start_v129_fixture(db)?;
        let tx = db.transaction()?;
        let identity = AgentIdentityRecord::new(
            "stale-seal-agent",
            AgentKind::Named,
            AgentVisibility::Public,
            AgentOwnership::SelfOwned,
            AgentProfilePreset::PublicNamed,
            None,
            None,
        );
        upsert_agent_identity_tx(&tx, &identity)?;
        tx.execute(
            "INSERT INTO episode_continuity_seeds
               (seed_id,agent_id,policy_version,boundary_id,identity_incarnation,source_kind,
                roots_json,candidate_payloads_json,import_required,captured_at)
             SELECT 'stale-seed',?1,1,value,?2,'upgrade_identity','{}','{}',0,'2026-01-01T00:00:00Z'
             FROM runtime_metadata WHERE key=?3",
            params![
                identity.agent_id,
                identity.incarnation,
                UPGRADE_BOUNDARY_KEY
            ],
        )?;
        tx.execute(
            "INSERT OR REPLACE INTO agent_episode_continuity
               (agent_id,identity_incarnation,policy_version,mode,seed_id,bound_at)
             VALUES (?1,?2,1,'legacy_adopted','stale-seed','2026-01-01T00:00:00Z')",
            params![identity.agent_id, identity.incarnation],
        )?;

        // Valid Message, Brief (where content_hash hashes brief text, not payload_json),
        // hashless ToolExecution, and tampered Message.
        let mut valid_msg = MessageEnvelope::new(
            &identity.agent_id,
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: None,
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: "hello from v123 repaired history".into(),
            },
        );
        valid_msg.id = "msg-valid".into();
        let (valid_msg, _) = append_message_tx(&tx, &valid_msg)?;
        let (valid_msg_seq, valid_msg_created, valid_msg_payload): (i64, String, String) = tx
            .query_row(
                "SELECT message_seq,created_at,payload_json FROM messages WHERE evidence_id='msg-valid'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?;
        let valid_msg_digest = bytes_digest(valid_msg_payload.as_bytes());
        let valid_msg_fp = serde_json::json!({
            "content_hash": format!("sha256:{valid_msg_digest}"),
            "sequence": valid_msg_seq,
            "turn_index": null,
            "created_at": valid_msg_created,
            "owner_kind": null,
            "owner_id": null,
            "revision_marker": "canonical_body",
            "payload_bytes": valid_msg_payload.len(),
            "related_turn_id": null,
            "frozen_payload_digest": valid_msg_digest,
        })
        .to_string();

        let mut brief = BriefRecord::new(
            &identity.agent_id,
            BriefKind::Result,
            "brief text whose hash differs from payload_json",
            None,
            None,
        );
        brief.id = "brief-valid".into();
        let brief_text_hash = format!("sha256:{}", bytes_digest(b"brief text"));
        let brief_payload = serde_json::to_string(&brief)?;
        let brief_digest = bytes_digest(brief_payload.as_bytes());
        let brief_created = brief.created_at.to_rfc3339();
        tx.execute(
            "INSERT INTO briefs(evidence_id,agent_id,created_at,kind,content_hash,payload_json,created_event_seq)
             VALUES ('brief-valid',?1,?2,'result',?3,?4,0)",
            params![identity.agent_id, brief_created, brief_text_hash, brief_payload],
        )?;
        let brief_fp = serde_json::json!({
            "content_hash": brief_text_hash,
            "sequence": null,
            "turn_index": null,
            "created_at": brief_created,
            "owner_kind": null,
            "owner_id": null,
            "revision_marker": "0",
            "payload_bytes": brief_payload.len(),
            "related_turn_id": null,
        })
        .to_string();

        let tool_created = "2026-01-01T00:00:00Z".to_string();
        let tool_payload = serde_json::json!({
            "id": "tool-hashless",
            "agent_id": identity.agent_id,
            "turn_id": "turn-1",
            "tool_name": "shell",
            "input": {"cmd": "true"},
            "output": {"ok": true},
            "created_at": tool_created,
        })
        .to_string();
        let tool_digest = bytes_digest(tool_payload.as_bytes());
        tx.execute(
            "INSERT INTO tool_executions(evidence_id,agent_id,turn_id,kind,created_at,content_hash,payload_json)
             VALUES ('tool-hashless',?1,'turn-1','shell',?2,NULL,?3)",
            params![identity.agent_id, tool_created, tool_payload],
        )?;
        let tool_fp = serde_json::json!({
            "content_hash": null,
            "sequence": null,
            "turn_index": null,
            "created_at": tool_created,
            "owner_kind": null,
            "owner_id": null,
            "revision_marker": "canonical_body",
            "payload_bytes": tool_payload.len(),
            "related_turn_id": null,
        })
        .to_string();

        let mut tampered_msg = valid_msg.clone();
        tampered_msg.id = "msg-tampered".into();
        let _ = append_message_tx(&tx, &tampered_msg)?;
        let (tampered_seq, tampered_created, tampered_orig_payload): (i64, String, String) = tx
            .query_row(
                "SELECT message_seq,created_at,payload_json FROM messages WHERE evidence_id='msg-tampered'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?;
        let tampered_orig_digest = bytes_digest(tampered_orig_payload.as_bytes());
        let tampered_fp = serde_json::json!({
            "content_hash": format!("sha256:{tampered_orig_digest}"),
            "sequence": tampered_seq,
            "turn_index": null,
            "created_at": tampered_created,
            "owner_kind": null,
            "owner_id": null,
            "revision_marker": "canonical_body",
            "payload_bytes": tampered_orig_payload.len(),
            "related_turn_id": null,
            "frozen_payload_digest": tampered_orig_digest,
        })
        .to_string();
        tx.execute(
            "UPDATE messages SET payload_json='{\"tampered\":true}' WHERE evidence_id='msg-tampered'",
            [],
        )?;

        // Stale capture seal simulating v115/v119/v123/v124 in-place eligibility repair.
        tx.execute(
            "INSERT INTO input_evidence_captures VALUES ('stale-seed','upgrade',1,1,?1)",
            ["0".repeat(64)],
        )?;
        for (family, id, fp, digest, rev) in [
            (
                "message",
                "msg-valid",
                &valid_msg_fp,
                &valid_msg_digest,
                5_i64,
            ),
            ("brief", "brief-valid", &brief_fp, &brief_digest, 6_i64),
            (
                "tool_execution",
                "tool-hashless",
                &tool_fp,
                &tool_digest,
                7_i64,
            ),
            (
                "message",
                "msg-tampered",
                &tampered_fp,
                &tampered_orig_digest,
                8_i64,
            ),
        ] {
            tx.execute(
                "INSERT INTO input_evidence_eligibility
                 VALUES ('stale-seed','upgrade',?1,?2,?3,1)",
                params![family, id, fp],
            )?;
            tx.execute(
                "INSERT INTO input_evidence_current
                 (agent_id,identity_incarnation,family,record_id,revision,content_digest,
                  fingerprint_json,availability,qualification,seed_id)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,'present','legacy_prepared','stale-seed')",
                params![
                    identity.agent_id,
                    identity.incarnation,
                    family,
                    id,
                    rev,
                    digest,
                    fp
                ],
            )?;
        }
        tx.execute(
            "INSERT INTO input_query_birth_cursors(agent_id,identity_incarnation,high_water)
             VALUES (?1,?2,3)",
            params![identity.agent_id, identity.incarnation],
        )?;
        tx.execute(
            "INSERT INTO input_query_birth_members(agent_id,identity_incarnation,birth_seq,family,record_id)
             VALUES (?1,?2,2,'brief','brief-valid')",
            params![identity.agent_id, identity.incarnation],
        )?;
        tx.commit()?;

        Ok(identity)
    }

    pub(super) fn seed_v132_stale_seal_fixture(
        db: &mut rusqlite::Connection,
    ) -> Result<AgentIdentityRecord> {
        let identity = seed_v129_stale_seal_fixture(db)?;
        // Through v132, the stale outer capture seal causes all 4 records to be tombstoned.
        migrate_through(db, 132)?;
        let pre_v133_tombstones: i64 = db.query_row(
            "SELECT COUNT(*) FROM input_evidence_prune_tombstones WHERE agent_id=?1",
            [&identity.agent_id],
            |r| r.get(0),
        )?;
        assert_eq!(pre_v133_tombstones, 4);

        // Add a real user/retention prune tombstone that must NEVER be removed by v133.
        db.execute(
            "INSERT INTO input_evidence_prune_tombstones
               (agent_id,identity_incarnation,family,record_id,prune_revision)
             VALUES (?1,?2,'message','user-pruned-msg',99)",
            params![identity.agent_id, identity.incarnation],
        )?;

        Ok(identity)
    }

    #[test]
    fn v133_reclaims_stale_seal_and_brief_records_before_dropping_shadow_tables() -> Result<()> {
        use holon_storage::migrations::{
            RETIRED_SHADOW_QUALIFICATION_TABLES, RETIRED_SHADOW_QUALIFICATION_VIEWS,
        };

        let mut db = rusqlite::Connection::open_in_memory()?;
        let identity = seed_v132_stale_seal_fixture(&mut db)?;

        // Migrate v133: reclaims valid records, preserves tampered & user-pruned tombstones,
        // and physically drops all retired shadow views/tables.
        migrate_through(&mut db, 133)?;

        let msg_owner: (Option<i64>, Option<i64>) = db.query_row(
            "SELECT identity_incarnation,input_evidence_revision
             FROM messages WHERE agent_id=?1 AND evidence_id='msg-valid'",
            [&identity.agent_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        assert_eq!(msg_owner, (Some(1), Some(5)));

        let brief_owner: (Option<i64>, Option<i64>, Option<i64>) = db.query_row(
            "SELECT identity_incarnation,input_evidence_revision,input_evidence_birth_seq
             FROM briefs WHERE agent_id=?1 AND evidence_id='brief-valid'",
            [&identity.agent_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        assert_eq!(brief_owner, (Some(1), Some(6), Some(2)));

        let tool_owner: (Option<i64>, Option<i64>) = db.query_row(
            "SELECT identity_incarnation,input_evidence_revision
             FROM tool_executions WHERE agent_id=?1 AND evidence_id='tool-hashless'",
            [&identity.agent_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        assert_eq!(tool_owner, (Some(1), Some(7)));

        let tampered_owner: Option<i64> = db.query_row(
            "SELECT identity_incarnation FROM messages WHERE agent_id=?1 AND evidence_id='msg-tampered'",
            [&identity.agent_id],
            |r| r.get(0),
        )?;
        assert_eq!(tampered_owner, None);

        let remaining_tombstones: Vec<String> = db
            .prepare(
                "SELECT record_id FROM input_evidence_prune_tombstones
                 WHERE agent_id=?1 ORDER BY record_id",
            )?
            .query_map([&identity.agent_id], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        assert_eq!(
            remaining_tombstones,
            vec!["msg-tampered".to_string(), "user-pruned-msg".to_string()]
        );

        for retired in RETIRED_SHADOW_QUALIFICATION_VIEWS
            .iter()
            .chain(RETIRED_SHADOW_QUALIFICATION_TABLES)
        {
            let exists: bool = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name=?1)",
                [retired],
                |r| r.get(0),
            )?;
            assert!(!exists, "retired shadow object {retired} still exists");
        }
        Ok(())
    }
}

#[cfg(all(test, holon_lib_test_shard = "b"))]
#[path = "input_evidence_ownership_repair/v133_tests.rs"]
mod v133_tests;
