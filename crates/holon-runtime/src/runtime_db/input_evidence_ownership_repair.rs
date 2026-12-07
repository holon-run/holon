//! v132 repairs ownership in place, before any runtime evidence reads.
use anyhow::{ensure, Result};
use chrono::{DateTime, Utc};
use holon_storage::episode_continuity::bytes_digest;
use rusqlite::{params, OptionalExtension, Transaction};

use super::input_evidence_ownership_upgrade::TABLES;
use crate::{
    runtime::resident_input_evidence::{InputEvidenceFamily as Family, InputEvidenceKey as Key},
    types::{
        AgentIdentityRecord, AgentRegistryStatus, MessageEnvelope, QueueEntryRecord,
        QueueEntryStatus,
    },
};

pub(super) fn backfill_tx(tx: &Transaction<'_>) -> Result<()> {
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
        repair_history_tx(tx, agent, incarnation, now)?;
    }
    Ok(())
}

fn repair_queue_tx(
    tx: &Transaction<'_>,
    agent: &str,
    incarnation: i64,
    now: DateTime<Utc>,
) -> Result<()> {
    let mut candidates = tx.prepare_cached(
        "SELECT q.message_id,q.status,q.payload_json,
                m.identity_incarnation,m.payload_json,m.content_hash,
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
           AND q.status IN ('queued','interrupted') AND m.identity_incarnation IS NULL",
    )?;
    let candidates = candidates
        .query_map(params![agent, incarnation], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, Option<String>>(4)?,
                row.get::<_, Option<String>>(5)?,
                row.get::<_, i64>(6)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (id, status, queue_json, payload, hash, revision) in candidates {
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
        let valid = payload.as_deref().is_some_and(|payload| {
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
            let changed = tx.execute(
                "UPDATE messages SET identity_incarnation=?2,input_evidence_revision=?4,
                     input_evidence_birth_seq=(
                         SELECT b.birth_seq FROM input_query_birth_members b
                         JOIN input_query_birth_cursors c USING(agent_id,identity_incarnation)
                         WHERE b.agent_id=?1 AND b.identity_incarnation=?2 AND b.family='message'
                           AND b.record_id=?3 AND b.birth_seq>0 AND b.birth_seq<=c.high_water)
                 WHERE agent_id=?1 AND evidence_id=?3 AND identity_incarnation IS NULL",
                params![agent, incarnation, id, revision],
            )?;
            ensure!(changed == 1, "v132 live Message disappeared during repair");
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

fn repair_history_tx(
    tx: &Transaction<'_>,
    agent: &str,
    incarnation: i64,
    now: DateTime<Utc>,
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

    let mut verified_captures = std::collections::BTreeMap::new();
    for (family, table, key) in TABLES {
        let family_name = family.as_str();
        let mut candidates = tx.prepare(&format!(
            "SELECT c.record_id,c.revision,c.qualification,c.seed_id,c.content_digest,r.payload_json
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
            let changed = if proof {
                tx.prepare_cached(&format!(
                    "UPDATE {table} SET identity_incarnation=?2,input_evidence_revision=?4,
                     input_evidence_birth_seq=(
                         SELECT b.birth_seq FROM input_query_birth_members b
                         JOIN input_query_birth_cursors c USING(agent_id,identity_incarnation)
                         WHERE b.agent_id=?1 AND b.identity_incarnation=?2 AND b.family=?5
                           AND b.record_id=?3 AND b.birth_seq>0 AND b.birth_seq<=c.high_water)
                     WHERE agent_id=?1 AND {key}=?3 AND identity_incarnation IS NULL",
                ))?
                .execute(params![
                    agent,
                    incarnation,
                    id,
                    revision,
                    family_name
                ])?
            } else {
                0
            };
            if changed == 1 {
                record_audit_tx(
                    tx,
                    agent,
                    incarnation,
                    family_name,
                    id,
                    revision,
                    "recovered",
                    "v132_restored_proven_historical_ownership",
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
        let body_matches = if let Some(frozen) = fingerprint["frozen_payload_digest"].as_str() {
            frozen == digest
        } else if matches!(family, Family::Brief | Family::ToolExecution) {
            // Brief.content_hash hashes brief text rather than payload_json, and
            // legacy hashless ToolExecution fingerprints omit both hashes.
            serde_json::from_value::<super::input_evidence_ownership_upgrade::Fingerprint>(
                fingerprint,
            )
            .ok()
            .is_some_and(|parsed| {
                super::input_evidence_ownership_upgrade::validate_canonical(
                    tx,
                    agent,
                    family,
                    id,
                    &parsed,
                    Some(digest),
                )
                .is_ok()
            })
        } else {
            fingerprint["content_hash"]
                .as_str()
                .and_then(|hash| hash.strip_prefix("sha256:"))
                == Some(digest)
        };
        if !body_matches {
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

fn capture_digest_matches_tx(
    tx: &Transaction<'_>,
    seed: &str,
    phase: &str,
    expected: &str,
) -> Result<bool> {
    let mut statement = tx.prepare_cached(
        "SELECT e.family,e.record_id,e.fingerprint_json,a.proof_json
         FROM input_evidence_eligibility e
         LEFT JOIN input_evidence_seed_attempt_turns a ON a.seed_id=e.seed_id
           AND a.capture_phase=e.capture_phase AND e.family='attempt' AND a.attempt_id=e.record_id
         WHERE e.seed_id=?1 AND e.capture_phase=?2",
    )?;
    let mut rows = statement.query(params![seed, phase])?;
    let mut members = Vec::new();
    while let Some(row) = rows.next()? {
        let Ok(family) = Family::from_str(row.get_ref(0)?.as_str()?) else {
            continue;
        };
        members.push((
            Key::new(family, row.get::<_, String>(1)?),
            row.get::<_, String>(2)?,
            row.get::<_, Option<String>>(3)?,
        ));
    }
    members.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    let pairs = |sql: &str| -> Result<Vec<(String, String)>> {
        Ok(tx
            .prepare_cached(sql)?
            .query_map(params![seed, phase], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?)
    };
    let sources = pairs(
        "SELECT source_message_id,content_digest FROM input_evidence_execution_seed_sources
         WHERE seed_id=?1 AND capture_phase=?2 ORDER BY source_message_id",
    )?;
    let work = pairs(
        "SELECT work_item_id,presence FROM input_evidence_execution_seed_work
         WHERE seed_id=?1 AND capture_phase=?2 ORDER BY work_item_id",
    )?;
    let matches = |sources: Vec<(String, String)>, work: Vec<(String, String)>| -> Result<bool> {
        let sources = bytes_digest(&serde_json::to_vec(&sources)?);
        let work = bytes_digest(&serde_json::to_vec(&work)?);
        if bytes_digest(&serde_json::to_vec(&(&members, &sources, &work))?) == expected {
            return Ok(true);
        }
        // Older seals predate the Attempt/Turn proof column.
        if members.iter().any(|(_, _, proof)| proof.is_some()) {
            let without_proofs: Vec<_> = members
                .iter()
                .map(|(key, fingerprint, _)| (key, fingerprint, None::<String>))
                .collect();
            return Ok(
                bytes_digest(&serde_json::to_vec(&(without_proofs, &sources, &work))?) == expected,
            );
        }
        Ok(false)
    };
    if matches(sources, work)? {
        return Ok(true);
    }
    if phase != "first_import" {
        return Ok(false);
    }

    // Like v130, rebuild first_import's selected subset: the observations
    // are keyed by seed and may still carry an earlier phase.
    let sources = pairs(
        "WITH selected AS (
           SELECT e.record_id AS id
           FROM input_evidence_eligibility e
           WHERE e.seed_id=?1 AND e.capture_phase=?2 AND e.mandatory=1 AND e.family='message'
           UNION
           SELECT json_extract(CASE WHEN json_valid(a.payload_json) THEN a.payload_json END,'$.source_message_id')
           FROM input_evidence_eligibility e
           JOIN episode_continuity_seeds s ON s.seed_id=e.seed_id
           JOIN execution_protocol_attempts a ON a.agent_id=s.agent_id AND a.attempt_id=e.record_id
           WHERE e.seed_id=?1 AND e.capture_phase=?2 AND e.mandatory=1 AND e.family='attempt'
         )
         SELECT o.source_message_id,o.content_digest
         FROM input_evidence_execution_seed_sources o JOIN selected ON selected.id=o.source_message_id
         WHERE o.seed_id=?1 ORDER BY o.source_message_id",
    )?;
    let work = pairs(
        "WITH selected AS (
           SELECT j.value AS id
           FROM episode_continuity_imports i JOIN json_each(
             CASE WHEN json_valid(i.roots_json) THEN i.roots_json END,'$.work_item_ids'
           ) j WHERE i.seed_id=?1 AND j.type='text'
           UNION
           SELECT e.record_id
           FROM input_evidence_eligibility e
           WHERE e.seed_id=?1 AND e.capture_phase=?2 AND e.mandatory=1 AND e.family='work_execution'
           UNION
           SELECT json_extract(CASE WHEN json_valid(m.payload_json) THEN m.payload_json END,'$.work_item_id')
           FROM input_evidence_eligibility e
           JOIN episode_continuity_seeds s ON s.seed_id=e.seed_id
           JOIN messages m ON m.agent_id=s.agent_id AND m.message_id=e.record_id
           WHERE e.seed_id=?1 AND e.capture_phase=?2 AND e.mandatory=1 AND e.family='message'
         )
         SELECT o.work_item_id,o.presence
         FROM input_evidence_execution_seed_work o JOIN selected ON selected.id=o.work_item_id
         WHERE o.seed_id=?1 ORDER BY o.work_item_id",
    )?;
    matches(sources, work)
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

const RESEAL_AUDIT_KEY: &str = "reseal_repaired_input_evidence_captures";

#[derive(Default, serde::Serialize)]
struct ResealCounts {
    budget: u64,
    mismatched_captures: usize,
    resealed_captures: usize,
    skipped_captures: usize,
    recovered_current: usize,
    recovered_fixed: usize,
    removed_tombstones: usize,
}

#[derive(Default)]
struct RepairBudget {
    total: u64,
    repaired_turn: bool,
    repaired_work_execution: bool,
}

/// v133: recover captures whose `input_evidence_captures.metadata_digest` went
/// stale because an earlier schema migration (`v123` / `v124`) updated
/// `input_evidence_eligibility.fingerprint_json` in place without resealing.
///
/// Pragmatic fail-closed recovery:
/// 1. Requires a non-zero recorded eligibility repair count in `runtime_metadata`,
///    bounds total mismatched captures by that count, and requires each resealed
///    capture to contain eligibility rows for a repaired family (`turn` / `work_execution`).
/// 2. Restricts continuity bindings to the validated current incarnation, verifies
///    boundary/policy/phase invariants, verifies the exact source observations hashed
///    by the replacement seal (including reused `first_import` observations), and
///    validates phase-local `legacy_prepared` current rows via `validate_canonical`.
/// 3. Recovers `legacy_prepared` current and seed-membership records across all proven
///    phases and `input_evidence_seed_recovery_current`, only deleting a
///    `v132_unproven_historical_ownership` tombstone when the canonical row is unowned
///    (`identity_incarnation IS NULL`).
pub(super) fn reseal_repaired_captures_tx(tx: &Transaction<'_>) -> Result<()> {
    use super::input_evidence_ownership_upgrade::{
        has_fixed_member, is_digest, table as family_table, validate_canonical,
        validate_capture_digest, validate_recovery_origin, CapturePhases, Fingerprint, Seed,
    };
    use holon_storage::episode_continuity::UPGRADE_BOUNDARY_KEY;

    for required in [
        "agent_identities",
        "agent_episode_continuity",
        "episode_continuity_seeds",
        "input_evidence_captures",
        "input_evidence_eligibility",
        "input_evidence_current",
        "input_evidence_prune_tombstones",
        "input_evidence_ownership_audit",
        "runtime_metadata",
    ] {
        let exists: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
            [required],
            |row| row.get(0),
        )?;
        if !exists {
            return Ok(());
        }
    }

    let budget = attributable_eligibility_repair_budget_tx(tx)?;
    if budget.total == 0 {
        return Ok(());
    }

    let Some(boundary): Option<String> = tx
        .query_row(
            "SELECT value FROM runtime_metadata WHERE key=?1",
            [UPGRADE_BOUNDARY_KEY],
            |row| row.get(0),
        )
        .optional()?
    else {
        return Ok(());
    };

    let has_recovery_current: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='input_evidence_seed_recovery_current')",
        [],
        |row| row.get(0),
    )?;
    let has_seed_membership: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type IN ('table','view') AND name='input_evidence_seed_membership')",
        [],
        |row| row.get(0),
    )?;

    let now = Utc::now();
    let mut counts = ResealCounts {
        budget: budget.total,
        ..Default::default()
    };

    struct SeedGroup {
        agent: String,
        incarnation: i64,
        seed_id: String,
        source_kind: String,
        boundary_id: String,
        imported: bool,
        valid_phases: CapturePhases,
        mismatched_phases: Vec<String>,
    }

    let mut stmt = tx.prepare(
        "SELECT i.agent_id, i.status, i.payload_json,
                e.identity_incarnation, e.mode, e.seed_id,
                s.boundary_id, s.policy_version, s.source_kind, s.identity_incarnation,
                s.import_required,
                imp.seed_id IS NOT NULL AS imported,
                imp.checkpoint_digest,
                c.capture_phase, c.policy_version, c.includes_tails, c.metadata_digest
         FROM agent_identities i
         JOIN agent_episode_continuity e
           ON e.agent_id = i.agent_id AND e.policy_version = 1
         JOIN episode_continuity_seeds s
           ON s.seed_id = e.seed_id AND s.agent_id = i.agent_id
         LEFT JOIN episode_continuity_imports imp
           ON imp.seed_id = s.seed_id
         JOIN input_evidence_captures c
           ON c.seed_id = s.seed_id
         WHERE i.status IN ('active', 'deleting')
           AND e.mode = 'legacy_adopted'
           AND e.seed_id IS NOT NULL",
    )?;
    let mut rows = stmt.query([])?;
    let mut groups: std::collections::BTreeMap<(String, i64, String), SeedGroup> =
        std::collections::BTreeMap::new();
    let mut mismatched_total = 0_usize;
    while let Some(row) = rows.next()? {
        let agent: String = row.get(0)?;
        let status: String = row.get(1)?;
        let Ok(identity) =
            serde_json::from_slice::<AgentIdentityRecord>(row.get_ref(2)?.as_bytes()?)
        else {
            continue;
        };
        if identity.agent_id != agent
            || identity.incarnation == 0
            || !matches!(
                (status.as_str(), &identity.status),
                ("active", AgentRegistryStatus::Active)
                    | ("deleting", AgentRegistryStatus::Deleting)
            )
        {
            continue;
        }
        let incarnation = i64::try_from(identity.incarnation)?;
        let binding_incarnation: i64 = row.get(3)?;
        if binding_incarnation != incarnation {
            continue;
        }
        let seed_id: String = row.get(5)?;
        let seed_boundary: String = row.get(6)?;
        let seed_policy: i64 = row.get(7)?;
        let source_kind: String = row.get(8)?;
        let seed_incarnation: Option<i64> = row.get(9)?;
        let import_required: bool = row.get(10)?;
        let imported: bool = row.get(11)?;
        let checkpoint_digest: Option<String> = row.get(12)?;
        let phase: String = row.get(13)?;
        let capture_policy: i64 = row.get(14)?;
        let includes_tails: bool = row.get(15)?;
        let stored_digest: String = row.get(16)?;

        let owner_ok = match source_kind.as_str() {
            "upgrade_identity" | "legacy_identity_import" => seed_incarnation == Some(incarnation),
            "upgrade_unbound" | "legacy_state_import" => seed_incarnation.is_none(),
            _ => false,
        };
        let import_ok =
            (!import_required || imported) && checkpoint_digest.as_deref().is_none_or(is_digest);
        let phase_ok = matches!(phase.as_str(), "upgrade" | "legacy_import" | "first_import")
            && if phase == "first_import" {
                imported && !includes_tails
            } else {
                includes_tails
            };
        if seed_boundary != boundary
            || seed_policy != 1
            || capture_policy != 1
            || !owner_ok
            || !import_ok
            || !phase_ok
            || !is_digest(&stored_digest)
        {
            continue;
        }
        let group = groups
            .entry((agent.clone(), incarnation, seed_id.clone()))
            .or_insert_with(|| SeedGroup {
                agent,
                incarnation,
                seed_id: seed_id.clone(),
                source_kind,
                boundary_id: seed_boundary,
                imported,
                valid_phases: CapturePhases::new(),
                mismatched_phases: Vec::new(),
            });
        if validate_capture_digest(tx, &seed_id, &phase, &stored_digest).is_ok() {
            group.valid_phases.insert(phase);
        } else {
            group.mismatched_phases.push(phase);
            mismatched_total += 1;
        }
    }
    drop(rows);
    drop(stmt);

    counts.mismatched_captures = mismatched_total;
    if mismatched_total == 0 {
        write_reseal_metadata_tx(tx, &counts, now)?;
        return Ok(());
    }
    if (mismatched_total as u64) > budget.total {
        counts.skipped_captures = mismatched_total;
        tracing::warn!(
            schema_version = 133,
            mismatched_captures = mismatched_total,
            budget = budget.total,
            "mismatched input_evidence_captures exceed recorded eligibility repair count; leaving captures unchanged"
        );
        write_reseal_metadata_tx(tx, &counts, now)?;
        return Ok(());
    }

    for group in groups.into_values() {
        if group.mismatched_phases.is_empty() {
            continue;
        }
        let mut proven_phases = group.valid_phases;
        let mut resealed_any = false;

        for phase in group.mismatched_phases {
            if !capture_has_repaired_family_tx(tx, &group.seed_id, &phase, &budget)? {
                counts.skipped_captures += 1;
                continue;
            }
            let Some(verified_sources) =
                load_verified_capture_sources_tx(tx, &group.seed_id, &phase)?
            else {
                counts.skipped_captures += 1;
                continue;
            };

            // Verify every non-tombstoned legacy_prepared current record that
            // belongs to THIS capture phase matches both eligibility and its
            // canonical table row byte-for-byte. Records belonging only to
            // another phase or to input_evidence_seed_recovery_current are
            // validated below at the seed level.
            let mut phase_current_stmt = tx.prepare_cached(
                "SELECT c.family, c.record_id, c.content_digest,
                        e.fingerprint_json,
                        EXISTS(SELECT 1 FROM input_evidence_prune_tombstones p
                               WHERE p.agent_id = c.agent_id
                                 AND p.identity_incarnation = c.identity_incarnation
                                 AND p.family = c.family AND p.record_id = c.record_id) AS has_tombstone,
                        EXISTS(SELECT 1 FROM input_evidence_ownership_audit a
                               WHERE a.agent_id = c.agent_id
                                 AND a.identity_incarnation = c.identity_incarnation
                                 AND a.family = c.family AND a.record_id = c.record_id
                                 AND a.disposition = 'degraded'
                                 AND a.reason = 'v132_unproven_historical_ownership') AS v132_degraded
                 FROM input_evidence_current c
                 JOIN input_evidence_eligibility e
                   ON e.seed_id = ?3 AND e.capture_phase = ?4
                  AND e.family = c.family AND e.record_id = c.record_id
                 WHERE c.agent_id = ?1 AND c.identity_incarnation = ?2
                   AND c.availability = 'present'
                   AND c.qualification = 'legacy_prepared'
                   AND c.seed_id = ?3
                   AND typeof(c.revision) = 'integer' AND c.revision > 0
                   AND c.record_id <> ''",
            )?;
            let phase_rows = phase_current_stmt
                .query_map(
                    params![group.agent, group.incarnation, group.seed_id, phase],
                    |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, String>(1)?,
                            row.get::<_, Option<String>>(2)?,
                            row.get::<_, String>(3)?,
                            row.get::<_, bool>(4)?,
                            row.get::<_, bool>(5)?,
                        ))
                    },
                )?
                .collect::<rusqlite::Result<Vec<_>>>()?;

            let mut phase_valid = true;
            for (fam_str, record_id, current_digest, elig_fp, has_tombstone, v132_degraded) in
                phase_rows
            {
                if has_tombstone && !v132_degraded {
                    continue;
                }
                let Ok(family) = Family::from_str(&fam_str) else {
                    phase_valid = false;
                    break;
                };
                let Some(current_digest) = current_digest else {
                    phase_valid = false;
                    break;
                };
                let Ok(parsed_fp) = serde_json::from_str::<Fingerprint>(&elig_fp) else {
                    phase_valid = false;
                    break;
                };
                if validate_canonical(
                    tx,
                    &group.agent,
                    family,
                    &record_id,
                    &parsed_fp,
                    Some(&current_digest),
                )
                .is_err()
                {
                    phase_valid = false;
                    break;
                }
            }

            if !phase_valid {
                counts.skipped_captures += 1;
                continue;
            }

            let new_digest =
                compute_canonical_capture_digest_tx(tx, &group.seed_id, &phase, &verified_sources)?;
            tx.execute(
                "UPDATE input_evidence_captures
                 SET metadata_digest = ?3
                 WHERE seed_id = ?1 AND capture_phase = ?2",
                params![group.seed_id, phase, new_digest],
            )?;
            validate_capture_digest(tx, &group.seed_id, &phase, &new_digest)?;
            counts.resealed_captures += 1;
            proven_phases.insert(phase);
            resealed_any = true;
        }

        if !resealed_any {
            continue;
        }

        let upgrade_seed = Seed {
            id: &group.seed_id,
            source: &group.source_kind,
            boundary: &group.boundary_id,
            imported: group.imported,
        };

        // Recover legacy_prepared current records for this seed across all
        // proven phases and input_evidence_seed_recovery_current (mirroring v130).
        let mut current_stmt = tx.prepare_cached(
            "SELECT c.family, c.record_id, c.revision, c.content_digest, c.fingerprint_json,
                    EXISTS(SELECT 1 FROM input_evidence_prune_tombstones p
                           WHERE p.agent_id = c.agent_id
                             AND p.identity_incarnation = c.identity_incarnation
                             AND p.family = c.family AND p.record_id = c.record_id) AS has_tombstone,
                    EXISTS(SELECT 1 FROM input_evidence_ownership_audit a
                           WHERE a.agent_id = c.agent_id
                             AND a.identity_incarnation = c.identity_incarnation
                             AND a.family = c.family AND a.record_id = c.record_id
                             AND a.disposition = 'degraded'
                             AND a.reason = 'v132_unproven_historical_ownership') AS v132_degraded
             FROM input_evidence_current c
             WHERE c.agent_id = ?1 AND c.identity_incarnation = ?2
               AND c.availability = 'present'
               AND c.qualification = 'legacy_prepared'
               AND c.seed_id = ?3
               AND typeof(c.revision) = 'integer' AND c.revision > 0
               AND c.record_id <> ''",
        )?;
        let current_rows = current_stmt
            .query_map(
                params![group.agent, group.incarnation, group.seed_id],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, i64>(2)?,
                        row.get::<_, Option<String>>(3)?,
                        row.get::<_, String>(4)?,
                        row.get::<_, bool>(5)?,
                        row.get::<_, bool>(6)?,
                    ))
                },
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        for (
            fam_str,
            record_id,
            revision,
            current_digest,
            current_fp_json,
            has_tombstone,
            v132_degraded,
        ) in current_rows
        {
            if has_tombstone && !v132_degraded {
                // Respect pre-existing non-v132 prune tombstones.
                continue;
            }
            let Ok(family) = Family::from_str(&fam_str) else {
                continue;
            };
            let Some(current_digest) = current_digest else {
                continue;
            };
            let Ok(current_fp) = serde_json::from_str::<Fingerprint>(&current_fp_json) else {
                continue;
            };
            let in_recovery_current = has_recovery_current
                && tx
                    .prepare_cached(
                        "SELECT EXISTS(SELECT 1 FROM input_evidence_seed_recovery_current
                                       WHERE seed_id = ?1 AND family = ?2 AND record_id = ?3)",
                    )?
                    .query_row(params![group.seed_id, family.as_str(), record_id], |row| {
                        row.get::<_, bool>(0)
                    })?;
            let proven_member = if in_recovery_current {
                validate_recovery_origin(
                    tx,
                    &group.agent,
                    &upgrade_seed,
                    &proven_phases,
                    family,
                    &record_id,
                )
                .is_ok()
            } else {
                has_fixed_member(tx, &group.seed_id, family, &record_id, &proven_phases)?
            };
            if !proven_member {
                continue;
            }
            if validate_canonical(
                tx,
                &group.agent,
                family,
                &record_id,
                &current_fp,
                Some(&current_digest),
            )
            .is_err()
            {
                continue;
            }
            let (table, key) = family_table(family);
            // Only remove a v132 tombstone if the canonical row is still unowned;
            // if another incarnation owns it, preserve the tombstone.
            let is_unowned: bool = tx
                .prepare_cached(&format!(
                    "SELECT EXISTS(SELECT 1 FROM {table}
                       WHERE agent_id = ?1 AND {key} = ?2 AND identity_incarnation IS NULL)"
                ))?
                .query_row(params![group.agent, record_id], |row| row.get(0))?;
            if !is_unowned {
                continue;
            }
            if v132_degraded {
                let removed = tx
                    .prepare_cached(
                        "DELETE FROM input_evidence_prune_tombstones
                         WHERE agent_id = ?1 AND identity_incarnation = ?2
                           AND family = ?3 AND record_id = ?4",
                    )?
                    .execute(params![
                        group.agent,
                        group.incarnation,
                        family.as_str(),
                        record_id
                    ])?;
                counts.removed_tombstones += removed;
            }
            let changed = tx
                .prepare_cached(&format!(
                    "UPDATE {table}
                     SET identity_incarnation = ?2,
                         input_evidence_revision = ?4,
                         input_evidence_birth_seq = (
                             SELECT b.birth_seq
                             FROM input_query_birth_members b
                             JOIN input_query_birth_cursors c USING(agent_id, identity_incarnation)
                             WHERE b.agent_id = ?1 AND b.identity_incarnation = ?2
                               AND b.family = ?5 AND b.record_id = ?3
                               AND b.birth_seq > 0 AND b.birth_seq <= c.high_water)
                     WHERE agent_id = ?1 AND {key} = ?3 AND identity_incarnation IS NULL
                       AND NOT EXISTS (
                           SELECT 1 FROM input_evidence_prune_tombstones p
                           WHERE p.agent_id = ?1 AND p.identity_incarnation = ?2
                             AND p.family = ?5 AND p.record_id = ?3)"
                ))?
                .execute(params![
                    group.agent,
                    group.incarnation,
                    record_id,
                    revision,
                    family.as_str()
                ])?;
            if changed == 1 {
                counts.recovered_current += 1;
                record_audit_tx(
                    tx,
                    &group.agent,
                    group.incarnation,
                    family.as_str(),
                    &record_id,
                    revision,
                    "recovered",
                    "v133_resealed_migration_repaired_capture",
                    now,
                )?;
            }
        }

        // Also backfill non-current historical records from seed membership
        // (fixed phases + startup_recovery) that v130 skipped due to the stale seal.
        let membership_rows: Vec<(String, String, String, String, i64)> = if has_seed_membership
            && has_recovery_current
        {
            let mut stmt = tx.prepare_cached(
                "SELECT m.family, m.record_id, m.fingerprint_json, m.capture_phase, COALESCE(r.revision, 1)
                 FROM input_evidence_seed_membership m
                 LEFT JOIN input_evidence_seed_recovery_current r
                   ON r.seed_id = m.seed_id AND r.family = m.family AND r.record_id = m.record_id
                 WHERE m.seed_id = ?1
                   AND NOT EXISTS (
                       SELECT 1 FROM input_evidence_current c
                       WHERE c.agent_id = ?2 AND c.family = m.family AND c.record_id = m.record_id
                   )
                   AND NOT EXISTS (
                       SELECT 1 FROM input_query_birth_members b
                       WHERE b.agent_id = ?2 AND b.identity_incarnation <> ?3
                         AND b.family = m.family AND b.record_id = m.record_id
                   )
                 ORDER BY m.family, m.record_id, m.capture_phase",
            )?;
            let rows = stmt
                .query_map(
                    params![group.seed_id, group.agent, group.incarnation],
                    |row| {
                        Ok((
                            row.get(0)?,
                            row.get(1)?,
                            row.get(2)?,
                            row.get(3)?,
                            row.get(4)?,
                        ))
                    },
                )?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        } else {
            let mut stmt = tx.prepare_cached(
                "SELECT e.family, e.record_id, e.fingerprint_json, e.capture_phase, 1
                 FROM input_evidence_eligibility e
                 WHERE e.seed_id = ?1
                   AND NOT EXISTS (
                       SELECT 1 FROM input_evidence_current c
                       WHERE c.agent_id = ?2 AND c.family = e.family AND c.record_id = e.record_id
                   )
                   AND NOT EXISTS (
                       SELECT 1 FROM input_query_birth_members b
                       WHERE b.agent_id = ?2 AND b.identity_incarnation <> ?3
                         AND b.family = e.family AND b.record_id = e.record_id
                   )
                 ORDER BY e.family, e.record_id, e.capture_phase",
            )?;
            let rows = stmt
                .query_map(
                    params![group.seed_id, group.agent, group.incarnation],
                    |row| {
                        Ok((
                            row.get(0)?,
                            row.get(1)?,
                            row.get(2)?,
                            row.get(3)?,
                            row.get(4)?,
                        ))
                    },
                )?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };

        for (fam_str, record_id, fp_json, phase, revision) in membership_rows {
            let Ok(family) = Family::from_str(&fam_str) else {
                continue;
            };
            if revision <= 0 || record_id.is_empty() {
                continue;
            }
            if phase == "startup_recovery" {
                if !has_recovery_current
                    || validate_recovery_origin(
                        tx,
                        &group.agent,
                        &upgrade_seed,
                        &proven_phases,
                        family,
                        &record_id,
                    )
                    .is_err()
                {
                    continue;
                }
            } else if !proven_phases.contains(phase.as_str()) {
                continue;
            }
            let (table, key) = family_table(family);
            let is_unbound: bool = tx
                .prepare_cached(&format!(
                    "SELECT EXISTS(SELECT 1 FROM {table}
                       WHERE agent_id = ?1 AND {key} = ?2 AND identity_incarnation IS NULL)"
                ))?
                .query_row(params![group.agent, record_id], |row| row.get(0))?;
            if !is_unbound {
                continue;
            }
            let Ok(parsed_fp) = serde_json::from_str::<Fingerprint>(&fp_json) else {
                continue;
            };
            if validate_canonical(tx, &group.agent, family, &record_id, &parsed_fp, None).is_err() {
                continue;
            }
            let changed = tx
                .prepare_cached(&format!(
                    "UPDATE {table}
                     SET identity_incarnation = ?2,
                         input_evidence_revision = ?4,
                         input_evidence_birth_seq = (
                             SELECT b.birth_seq
                             FROM input_query_birth_members b
                             JOIN input_query_birth_cursors c USING(agent_id, identity_incarnation)
                             WHERE b.agent_id = ?1 AND b.identity_incarnation = ?2
                               AND b.family = ?5 AND b.record_id = ?3
                               AND b.birth_seq > 0 AND b.birth_seq <= c.high_water)
                     WHERE agent_id = ?1 AND {key} = ?3 AND identity_incarnation IS NULL
                       AND NOT EXISTS (
                           SELECT 1 FROM input_evidence_prune_tombstones p
                           WHERE p.agent_id = ?1 AND p.identity_incarnation = ?2
                             AND p.family = ?5 AND p.record_id = ?3)"
                ))?
                .execute(params![
                    group.agent,
                    group.incarnation,
                    record_id,
                    revision,
                    family.as_str()
                ])?;
            counts.recovered_fixed += changed;
        }
    }

    if counts.resealed_captures > 0 || counts.skipped_captures > 0 {
        tracing::info!(
            schema_version = 133,
            resealed_captures = counts.resealed_captures,
            skipped_captures = counts.skipped_captures,
            recovered_current = counts.recovered_current,
            recovered_fixed = counts.recovered_fixed,
            removed_tombstones = counts.removed_tombstones,
            "completed v133 input_evidence_captures reseal and ownership recovery"
        );
    }
    write_reseal_metadata_tx(tx, &counts, now)?;
    Ok(())
}

fn attributable_eligibility_repair_budget_tx(tx: &Transaction<'_>) -> Result<RepairBudget> {
    let mut budget = RepairBudget::default();
    if let Some(raw) = tx
        .query_row(
            "SELECT value FROM runtime_metadata
             WHERE key = 'repair_retired_destructive_operation_turn_fingerprints'",
            [],
            |row| row.get::<_, String>(0),
        )
        .optional()?
    {
        if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&raw) {
            let v123_turns = parsed["repaired"]["input_evidence_eligibility"]
                .as_u64()
                .unwrap_or(0);
            if v123_turns > 0 {
                budget.repaired_turn = true;
                budget.total = budget.total.saturating_add(v123_turns);
            }
        }
    }
    if let Some(raw) = tx
        .query_row(
            "SELECT value FROM runtime_metadata
             WHERE key = 'repair_turn_terminal_and_work_execution_input_evidence'",
            [],
            |row| row.get::<_, String>(0),
        )
        .optional()?
    {
        if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&raw) {
            let v124_turns = parsed["repaired_terminal_turn"]["input_evidence_eligibility"]
                .as_u64()
                .unwrap_or(0);
            if v124_turns > 0 {
                budget.repaired_turn = true;
                budget.total = budget.total.saturating_add(v124_turns);
            }
            let v124_work = parsed["repaired_repair_tool_work_execution"]
                ["input_evidence_eligibility"]
                .as_u64()
                .unwrap_or(0);
            if v124_work > 0 {
                budget.repaired_work_execution = true;
                budget.total = budget.total.saturating_add(v124_work);
            }
        }
    }
    Ok(budget)
}

fn capture_has_repaired_family_tx(
    tx: &Transaction<'_>,
    seed_id: &str,
    capture_phase: &str,
    budget: &RepairBudget,
) -> Result<bool> {
    let mut stmt = tx.prepare_cached(
        "SELECT EXISTS(
             SELECT 1 FROM input_evidence_eligibility
             WHERE seed_id = ?1 AND capture_phase = ?2
               AND ((?3 = 1 AND family = 'turn')
                 OR (?4 = 1 AND family = 'work_execution'))
         )",
    )?;
    Ok(stmt.query_row(
        params![
            seed_id,
            capture_phase,
            i64::from(budget.repaired_turn),
            i64::from(budget.repaired_work_execution),
        ],
        |row| row.get(0),
    )?)
}

/// Loads and verifies the exact source observations that belong to a capture's
/// seal. For `first_import`, this spans all stored phases of `seed_id` because
/// `first_import` reuses earlier `upgrade`/`legacy_import` source observations.
fn load_verified_capture_sources_tx(
    tx: &Transaction<'_>,
    seed_id: &str,
    capture_phase: &str,
) -> Result<Option<Vec<(String, String)>>> {
    let sql = if capture_phase == "first_import" {
        "WITH selected AS (
           SELECT e.record_id AS id
           FROM input_evidence_eligibility e
           WHERE e.seed_id=?1 AND e.capture_phase=?2 AND e.mandatory=1 AND e.family='message'
           UNION
           SELECT json_extract(CASE WHEN json_valid(a.payload_json) THEN a.payload_json END,'$.source_message_id')
           FROM input_evidence_eligibility e
           JOIN episode_continuity_seeds s ON s.seed_id=e.seed_id
           JOIN execution_protocol_attempts a ON a.agent_id=s.agent_id AND a.attempt_id=e.record_id
           WHERE e.seed_id=?1 AND e.capture_phase=?2 AND e.mandatory=1 AND e.family='attempt'
         )
         SELECT o.source_message_id, o.metadata_json, o.content_digest
         FROM input_evidence_execution_seed_sources o
         JOIN selected ON selected.id = o.source_message_id
         WHERE o.seed_id = ?1
         ORDER BY o.source_message_id"
    } else {
        "SELECT source_message_id, metadata_json, content_digest
         FROM input_evidence_execution_seed_sources
         WHERE seed_id = ?1 AND capture_phase = ?2
         ORDER BY source_message_id"
    };
    let mut stmt = tx.prepare_cached(sql)?;
    let mut rows = stmt.query(params![seed_id, capture_phase])?;
    let mut verified = Vec::new();
    while let Some(row) = rows.next()? {
        let source_message_id: String = row.get(0)?;
        let metadata_json = row.get_ref(1)?.as_str()?;
        let content_digest: String = row.get(2)?;
        if bytes_digest(metadata_json.as_bytes()) != content_digest {
            return Ok(None);
        }
        verified.push((source_message_id, content_digest));
    }
    Ok(Some(verified))
}

fn compute_canonical_capture_digest_tx(
    tx: &Transaction<'_>,
    seed_id: &str,
    capture_phase: &str,
    verified_sources: &[(String, String)],
) -> Result<String> {
    let mut stmt = tx.prepare_cached(
        "SELECT e.family, e.record_id, e.fingerprint_json, a.proof_json
         FROM input_evidence_eligibility e
         LEFT JOIN input_evidence_seed_attempt_turns a
           ON a.seed_id = e.seed_id AND a.capture_phase = e.capture_phase
          AND e.family = 'attempt' AND a.attempt_id = e.record_id
         WHERE e.seed_id = ?1 AND e.capture_phase = ?2",
    )?;
    let mut rows = stmt.query(params![seed_id, capture_phase])?;
    let mut members = Vec::new();
    while let Some(row) = rows.next()? {
        let Ok(family) = Family::from_str(row.get_ref(0)?.as_str()?) else {
            continue;
        };
        members.push((
            Key::new(family, row.get::<_, String>(1)?),
            row.get::<_, String>(2)?,
            row.get::<_, Option<String>>(3)?,
        ));
    }
    members.sort_unstable_by(|a, b| a.0.cmp(&b.0));

    let pairs = |sql: &str| -> Result<Vec<(String, String)>> {
        Ok(tx
            .prepare_cached(sql)?
            .query_map(params![seed_id, capture_phase], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })?
            .collect::<rusqlite::Result<_>>()?)
    };
    let work = if capture_phase == "first_import" {
        pairs(
            "WITH selected AS (
               SELECT j.value AS id
               FROM episode_continuity_imports i JOIN json_each(
                 CASE WHEN json_valid(i.roots_json) THEN i.roots_json END,'$.work_item_ids'
               ) j WHERE i.seed_id=?1 AND j.type='text'
               UNION
               SELECT e.record_id
               FROM input_evidence_eligibility e
               WHERE e.seed_id=?1 AND e.capture_phase=?2 AND e.mandatory=1 AND e.family='work_execution'
               UNION
               SELECT json_extract(CASE WHEN json_valid(m.payload_json) THEN m.payload_json END,'$.work_item_id')
               FROM input_evidence_eligibility e
               JOIN episode_continuity_seeds s ON s.seed_id=e.seed_id
               JOIN messages m ON m.agent_id=s.agent_id AND m.message_id=e.record_id
               WHERE e.seed_id=?1 AND e.capture_phase=?2 AND e.mandatory=1 AND e.family='message'
             )
             SELECT o.work_item_id,o.presence
             FROM input_evidence_execution_seed_work o JOIN selected ON selected.id=o.work_item_id
             WHERE o.seed_id=?1 ORDER BY o.work_item_id",
        )?
    } else {
        pairs(
            "SELECT work_item_id,presence FROM input_evidence_execution_seed_work
             WHERE seed_id=?1 AND capture_phase=?2 ORDER BY work_item_id",
        )?
    };
    let sources_digest = bytes_digest(&serde_json::to_vec(verified_sources)?);
    let work_digest = bytes_digest(&serde_json::to_vec(&work)?);
    Ok(bytes_digest(&serde_json::to_vec(&(
        &members,
        &sources_digest,
        &work_digest,
    ))?))
}

fn write_reseal_metadata_tx(
    tx: &Transaction<'_>,
    counts: &ResealCounts,
    now: DateTime<Utc>,
) -> Result<()> {
    tx.execute(
        "INSERT INTO runtime_metadata (key, value, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?3)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
        params![
            RESEAL_AUDIT_KEY,
            serde_json::to_string(counts)?,
            now.to_rfc3339()
        ],
    )?;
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

    fn migrate_through(db: &mut rusqlite::Connection, version: i64) -> Result<()> {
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
        backfill_tx(&tx)?;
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
            backfill_tx(&tx)?;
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

    fn insert_sealed_upgrade_fixture(
        tx: &Transaction<'_>,
        agent_id: &str,
        incarnation: u64,
        seed_id: &str,
        turn_has_destructive_fence: bool,
        with_stale_seal: bool,
    ) -> Result<(String, String, String, String)> {
        use holon_storage::episode_continuity::UPGRADE_BOUNDARY_KEY;

        let created = "2026-10-30T20:31:49.157Z";
        let msg_id = "msg-hist-1".to_string();
        let fixed_msg_id = "msg-fixed-only-1".to_string();
        let turn_id = "turn-hist-1".to_string();
        let brief_id = "brief-hist-1".to_string();

        let msg_payload = serde_json::json!({
            "id": msg_id,
            "agent_id": agent_id,
            "kind": "operator_prompt",
            "created_at": created,
            "body": {"type": "text", "text": "hello"}
        })
        .to_string();
        let msg_digest = bytes_digest(msg_payload.as_bytes());
        let msg_hash = format!("sha256:{msg_digest}");
        tx.execute(
            "INSERT INTO messages
               (evidence_id,agent_id,turn_id,message_id,message_seq,created_at,kind,content_hash,payload_json)
             VALUES (?1,?2,?3,?1,10,?4,'operator_prompt',?5,?6)",
            params![msg_id, agent_id, turn_id, created, msg_hash, msg_payload],
        )?;
        tx.execute(
            "INSERT INTO conversation_input_assignments (message_id,agent_id,turn_id,revision,assigned_at)
             VALUES (?1,?2,?3,1,?4)",
            params![msg_id, agent_id, turn_id, created],
        )?;

        let fixed_payload = serde_json::json!({
            "id": fixed_msg_id,
            "agent_id": agent_id,
            "kind": "operator_prompt",
            "created_at": created,
            "body": {"type": "text", "text": "older fixed"}
        })
        .to_string();
        let fixed_digest = bytes_digest(fixed_payload.as_bytes());
        let fixed_hash = format!("sha256:{fixed_digest}");
        tx.execute(
            "INSERT INTO messages
               (evidence_id,agent_id,turn_id,message_id,message_seq,created_at,kind,content_hash,payload_json)
             VALUES (?1,?2,NULL,?1,5,?3,'operator_prompt',?4,?5)",
            params![fixed_msg_id, agent_id, created, fixed_hash, fixed_payload],
        )?;

        let mut turn_obj = serde_json::json!({
            "turn_id": turn_id,
            "turn_index": 1,
            "agent_id": agent_id,
            "created_at": created,
            "terminal_kind": "completed"
        });
        if turn_has_destructive_fence {
            turn_obj["destructive_operation_id"] = serde_json::json!("op-retired-1");
        }
        let turn_payload = turn_obj.to_string();
        let turn_digest = bytes_digest(turn_payload.as_bytes());
        tx.execute(
            "INSERT INTO turn_records
               (turn_id,turn_index,agent_id,trigger_message_id,terminal_kind,created_at,completed_at,payload_json)
             VALUES (?1,1,?2,?3,'completed',?4,?4,?5)",
            params![turn_id, agent_id, msg_id, created, turn_payload],
        )?;

        let brief_payload = serde_json::json!({
            "brief_id": brief_id,
            "agent_id": agent_id,
            "turn_id": turn_id,
            "text": "brief summary"
        })
        .to_string();
        let brief_digest = bytes_digest(brief_payload.as_bytes());
        let brief_text_hash = format!("sha256:{}", bytes_digest(b"brief summary"));
        tx.execute(
            "INSERT INTO briefs
               (evidence_id,agent_id,turn_id,message_id,created_at,kind,content_hash,payload_json,created_event_seq)
             VALUES (?1,?2,?3,?4,?5,'brief',?6,?7,42)",
            params![
                brief_id,
                agent_id,
                turn_id,
                msg_id,
                created,
                brief_text_hash,
                brief_payload
            ],
        )?;

        let boundary: String = tx.query_row(
            "SELECT value FROM runtime_metadata WHERE key=?1",
            [UPGRADE_BOUNDARY_KEY],
            |row| row.get(0),
        )?;
        tx.execute(
            "INSERT INTO episode_continuity_seeds
               (seed_id,agent_id,policy_version,boundary_id,identity_incarnation,source_kind,
                roots_json,candidate_payloads_json,import_required,captured_at)
             VALUES (?1,?2,1,?3,?4,'upgrade_identity','{}','{}',0,?5)",
            params![seed_id, agent_id, boundary, incarnation, created],
        )?;
        tx.execute(
            "INSERT INTO agent_episode_continuity (agent_id,identity_incarnation,policy_version,mode,seed_id,bound_at)
             VALUES (?1,?2,1,'legacy_adopted',?3,?4)
             ON CONFLICT(agent_id,identity_incarnation,policy_version) DO UPDATE SET
               mode='legacy_adopted',seed_id=excluded.seed_id",
            params![agent_id, incarnation, seed_id, created],
        )?;

        let msg_fp = serde_json::json!({
            "content_hash": msg_hash,
            "sequence": 10,
            "turn_index": null,
            "created_at": created,
            "owner_kind": null,
            "owner_id": null,
            "revision_marker": "canonical_body",
            "payload_bytes": msg_payload.len(),
            "related_turn_id": turn_id,
        })
        .to_string();
        let fixed_fp = serde_json::json!({
            "content_hash": fixed_hash,
            "sequence": 5,
            "turn_index": null,
            "created_at": created,
            "owner_kind": null,
            "owner_id": null,
            "revision_marker": "canonical_body",
            "payload_bytes": fixed_payload.len(),
            "related_turn_id": null,
        })
        .to_string();
        let turn_fp_elig = serde_json::json!({
            "content_hash": null,
            "sequence": null,
            "turn_index": 1,
            "created_at": created,
            "owner_kind": null,
            "owner_id": null,
            "revision_marker": "canonical_body",
            "payload_bytes": turn_payload.len(),
            "related_turn_id": null,
            "frozen_payload_digest": turn_digest,
        })
        .to_string();
        let turn_fp_current = serde_json::json!({
            "content_hash": null,
            "sequence": null,
            "turn_index": 1,
            "created_at": created,
            "owner_kind": null,
            "owner_id": null,
            "revision_marker": "canonical_body",
            "payload_bytes": turn_payload.len(),
            "related_turn_id": null,
        })
        .to_string();
        let brief_fp = serde_json::json!({
            "content_hash": brief_text_hash,
            "sequence": null,
            "turn_index": null,
            "created_at": created,
            "owner_kind": null,
            "owner_id": null,
            "revision_marker": "42",
            "payload_bytes": brief_payload.len(),
            "related_turn_id": null,
        })
        .to_string();

        for (family, id, fp, mandatory) in [
            ("message", &msg_id, &msg_fp, 1),
            ("message", &fixed_msg_id, &fixed_fp, 0),
            ("turn", &turn_id, &turn_fp_elig, 1),
            ("brief", &brief_id, &brief_fp, 1),
        ] {
            tx.execute(
                "INSERT INTO input_evidence_eligibility
                   (seed_id,capture_phase,family,record_id,fingerprint_json,mandatory)
                 VALUES (?1,'upgrade',?2,?3,?4,?5)",
                params![seed_id, family, id, fp, mandatory],
            )?;
        }

        let seal = if with_stale_seal {
            bytes_digest(b"stale-pre-v123-capture-seal")
        } else {
            compute_canonical_capture_digest_tx(tx, seed_id, "upgrade", &[])?
        };
        tx.execute(
            "INSERT INTO input_evidence_captures (seed_id,capture_phase,policy_version,includes_tails,metadata_digest)
             VALUES (?1,'upgrade',1,1,?2)",
            params![seed_id, seal],
        )?;

        for (family, id, digest, fp) in [
            ("message", &msg_id, &msg_digest, &msg_fp),
            ("turn", &turn_id, &turn_digest, &turn_fp_current),
            ("brief", &brief_id, &brief_digest, &brief_fp),
        ] {
            tx.execute(
                "INSERT INTO input_evidence_current
                   (agent_id,identity_incarnation,family,record_id,revision,content_digest,
                    fingerprint_json,availability,qualification,seed_id)
                 VALUES (?1,?2,?3,?4,1,?5,?6,'present','legacy_prepared',?7)",
                params![agent_id, incarnation, family, id, digest, fp, seed_id],
            )?;
        }

        Ok((msg_id, fixed_msg_id, turn_id, brief_id))
    }

    #[test]
    fn v123_reseals_capture_digest_so_v130_and_v132_preserve_ownership() -> Result<()> {
        let mut db = rusqlite::Connection::open_in_memory()?;
        ensure_migration_table(&db)?;
        for migration in MIGRATIONS.iter().filter(|m| m.version <= 120) {
            apply_migration(&mut db, migration)?;
        }
        let tx = db.transaction()?;
        let identity = AgentIdentityRecord::new(
            "v123-reseal-agent",
            AgentKind::Named,
            AgentVisibility::Public,
            AgentOwnership::SelfOwned,
            AgentProfilePreset::PublicNamed,
            None,
            None,
        );
        upsert_agent_identity_tx(&tx, &identity)?;
        tx.execute(
            "INSERT OR IGNORE INTO runtime_metadata (key,value,created_at,updated_at)
             VALUES (?1,'boundary-v123','2026-10-30T20:31:49.157Z','2026-10-30T20:31:49.157Z')",
            [holon_storage::episode_continuity::UPGRADE_BOUNDARY_KEY],
        )?;
        let (msg_id, fixed_msg_id, turn_id, brief_id) = insert_sealed_upgrade_fixture(
            &tx,
            &identity.agent_id,
            identity.incarnation,
            "seed-v123",
            true,
            false,
        )?;
        let seal_before: String = tx.query_row(
            "SELECT metadata_digest FROM input_evidence_captures WHERE seed_id='seed-v123'",
            [],
            |row| row.get(0),
        )?;
        tx.commit()?;

        migrate_through(&mut db, 133)?;

        let seal_after: String = db.query_row(
            "SELECT metadata_digest FROM input_evidence_captures WHERE seed_id='seed-v123'",
            [],
            |row| row.get(0),
        )?;
        assert_ne!(seal_before, seal_after, "v123 should have resealed capture");
        let tx = db.transaction()?;
        super::super::input_evidence_ownership_upgrade::validate_capture_digest(
            &tx,
            "seed-v123",
            "upgrade",
            &seal_after,
        )?;
        tx.commit()?;

        for (table, key, id) in [
            ("messages", "evidence_id", msg_id.as_str()),
            ("messages", "evidence_id", fixed_msg_id.as_str()),
            ("turn_records", "turn_id", turn_id.as_str()),
            ("briefs", "evidence_id", brief_id.as_str()),
        ] {
            let owner: Option<u64> = db.query_row(
                &format!("SELECT identity_incarnation FROM {table} WHERE {key}=?1"),
                [id],
                |row| row.get(0),
            )?;
            assert_eq!(owner, Some(identity.incarnation), "{table}:{id}");
        }
        let tombstones: i64 = db.query_row(
            "SELECT COUNT(*) FROM input_evidence_prune_tombstones WHERE agent_id=?1",
            [&identity.agent_id],
            |row| row.get(0),
        )?;
        assert_eq!(tombstones, 0);
        Ok(())
    }

    #[test]
    fn v133_reseals_stale_capture_from_prior_v123_and_recovers_v132_tombstones() -> Result<()> {
        let mut db = rusqlite::Connection::open_in_memory()?;
        start_v129_fixture(&mut db)?;
        let tx = db.transaction()?;
        let identity = AgentIdentityRecord::new(
            "v133-recover-agent",
            AgentKind::Named,
            AgentVisibility::Public,
            AgentOwnership::SelfOwned,
            AgentProfilePreset::PublicNamed,
            None,
            None,
        );
        upsert_agent_identity_tx(&tx, &identity)?;
        let (msg_id, fixed_msg_id, turn_id, brief_id) = insert_sealed_upgrade_fixture(
            &tx,
            &identity.agent_id,
            identity.incarnation,
            "seed-v133",
            false,
            true,
        )?;
        tx.execute(
            "INSERT INTO input_query_birth_cursors VALUES (?1,?2,50)",
            params![identity.agent_id, identity.incarnation],
        )?;
        tx.execute(
            "INSERT INTO input_query_birth_members VALUES (?1,?2,'message',?3,12)",
            params![identity.agent_id, identity.incarnation, msg_id],
        )?;
        // Record the v123 metadata proving 1 eligibility row was previously repaired without resealing.
        tx.execute(
            "INSERT OR REPLACE INTO runtime_metadata (key,value,created_at,updated_at)
             VALUES ('repair_retired_destructive_operation_turn_fingerprints',
                     '{\"repaired\":{\"input_evidence_current\":1,\"input_evidence_eligibility\":1,\"input_evidence_seed_recovery_current\":0}}',
                     '2026-11-29T00:00:00Z','2026-11-29T00:00:00Z')",
            [],
        )?;
        tx.commit()?;

        // v130 skips the stale capture; v132 degrades all 3 current records and inserts tombstones.
        migrate_through(&mut db, 132)?;
        let v132_tombstones: i64 = db.query_row(
            "SELECT COUNT(*) FROM input_evidence_prune_tombstones WHERE agent_id=?1",
            [&identity.agent_id],
            |row| row.get(0),
        )?;
        assert_eq!(v132_tombstones, 3);

        // v133 reseals the capture, removes the false v132 tombstones, and restores ownership.
        migrate_through(&mut db, 133)?;
        let v133_tombstones: i64 = db.query_row(
            "SELECT COUNT(*) FROM input_evidence_prune_tombstones WHERE agent_id=?1",
            [&identity.agent_id],
            |row| row.get(0),
        )?;
        assert_eq!(v133_tombstones, 0);

        for (table, key, id) in [
            ("messages", "evidence_id", msg_id.as_str()),
            ("messages", "evidence_id", fixed_msg_id.as_str()),
            ("turn_records", "turn_id", turn_id.as_str()),
            ("briefs", "evidence_id", brief_id.as_str()),
        ] {
            let owner: Option<u64> = db.query_row(
                &format!("SELECT identity_incarnation FROM {table} WHERE {key}=?1"),
                [id],
                |row| row.get(0),
            )?;
            assert_eq!(owner, Some(identity.incarnation), "{table}:{id}");
        }
        let birth: Option<i64> = db.query_row(
            "SELECT input_evidence_birth_seq FROM messages WHERE evidence_id=?1",
            [&msg_id],
            |row| row.get(0),
        )?;
        assert_eq!(birth, Some(12));

        let seal: String = db.query_row(
            "SELECT metadata_digest FROM input_evidence_captures WHERE seed_id='seed-v133'",
            [],
            |row| row.get(0),
        )?;
        let tx = db.transaction()?;
        super::super::input_evidence_ownership_upgrade::validate_capture_digest(
            &tx,
            "seed-v133",
            "upgrade",
            &seal,
        )?;
        tx.commit()?;
        Ok(())
    }

    #[test]
    fn v133_stays_fail_closed_without_repair_budget_or_with_drifted_body() -> Result<()> {
        for tamper_body in [false, true] {
            let mut db = rusqlite::Connection::open_in_memory()?;
            start_v129_fixture(&mut db)?;
            let tx = db.transaction()?;
            let identity = AgentIdentityRecord::new(
                "v133-reject-agent",
                AgentKind::Named,
                AgentVisibility::Public,
                AgentOwnership::SelfOwned,
                AgentProfilePreset::PublicNamed,
                None,
                None,
            );
            upsert_agent_identity_tx(&tx, &identity)?;
            let (msg_id, _, _, _) = insert_sealed_upgrade_fixture(
                &tx,
                &identity.agent_id,
                identity.incarnation,
                "seed-reject",
                false,
                true,
            )?;
            if tamper_body {
                tx.execute(
                    "INSERT OR REPLACE INTO runtime_metadata (key,value,created_at,updated_at)
                     VALUES ('repair_retired_destructive_operation_turn_fingerprints',
                             '{\"repaired\":{\"input_evidence_current\":0,\"input_evidence_eligibility\":1,\"input_evidence_seed_recovery_current\":0}}',
                             '2026-11-29T00:00:00Z','2026-11-29T00:00:00Z')",
                    [],
                )?;
                tx.execute(
                    "UPDATE messages SET payload_json='{\"tampered\":true}' WHERE evidence_id=?1",
                    [&msg_id],
                )?;
            }
            tx.commit()?;

            migrate_through(&mut db, 133)?;
            let owner: Option<u64> = db.query_row(
                "SELECT identity_incarnation FROM messages WHERE evidence_id=?1",
                [&msg_id],
                |row| row.get(0),
            )?;
            assert_eq!(owner, None, "tamper_body={tamper_body}");
            let tombstones: i64 = db.query_row(
                "SELECT COUNT(*) FROM input_evidence_prune_tombstones WHERE agent_id=?1",
                [&identity.agent_id],
                |row| row.get(0),
            )?;
            assert_eq!(tombstones, 3, "tamper_body={tamper_body}");
        }
        Ok(())
    }

    #[test]
    fn v133_ignores_retained_binding_from_older_incarnation() -> Result<()> {
        let mut db = rusqlite::Connection::open_in_memory()?;
        start_v129_fixture(&mut db)?;
        let tx = db.transaction()?;
        // Current identity is incarnation 2, while an older incarnation 1 retains a
        // legacy_adopted binding to an unbound seed with a stale capture seal.
        let mut identity = AgentIdentityRecord::new(
            "v133-recreated-agent",
            AgentKind::Named,
            AgentVisibility::Public,
            AgentOwnership::SelfOwned,
            AgentProfilePreset::PublicNamed,
            None,
            None,
        );
        identity.incarnation = 2;
        upsert_agent_identity_tx(&tx, &identity)?;
        let (_, fixed_msg_id, _, _) = insert_sealed_upgrade_fixture(
            &tx,
            &identity.agent_id,
            1,
            "seed-old-unbound",
            false,
            true,
        )?;
        // Switch seed to upgrade_unbound (identity_incarnation IS NULL) and give
        // incarnation 2 a fresh_empty binding while leaving incarnation 1's binding.
        tx.execute(
            "UPDATE episode_continuity_seeds
             SET source_kind='upgrade_unbound', identity_incarnation=NULL
             WHERE seed_id='seed-old-unbound'",
            [],
        )?;
        tx.execute(
            "INSERT OR REPLACE INTO agent_episode_continuity
               (agent_id,identity_incarnation,policy_version,mode,seed_id,bound_at)
             VALUES (?1,2,1,'fresh_empty',NULL,'2026-11-29T00:00:00Z')",
            [&identity.agent_id],
        )?;
        tx.execute(
            "INSERT OR REPLACE INTO runtime_metadata (key,value,created_at,updated_at)
             VALUES ('repair_retired_destructive_operation_turn_fingerprints',
                     '{\"repaired\":{\"input_evidence_current\":0,\"input_evidence_eligibility\":1,\"input_evidence_seed_recovery_current\":0}}',
                     '2026-11-29T00:00:00Z','2026-11-29T00:00:00Z')",
            [],
        )?;
        tx.commit()?;

        migrate_through(&mut db, 133)?;
        let owner: Option<u64> = db.query_row(
            "SELECT identity_incarnation FROM messages WHERE evidence_id=?1",
            [&fixed_msg_id],
            |row| row.get(0),
        )?;
        assert_eq!(
            owner, None,
            "fresh incarnation must not acquire history from a retained older incarnation binding"
        );
        Ok(())
    }

    #[test]
    fn v133_preserves_tombstone_when_canonical_row_belongs_to_conflicting_incarnation() -> Result<()>
    {
        let mut db = rusqlite::Connection::open_in_memory()?;
        start_v129_fixture(&mut db)?;
        let tx = db.transaction()?;
        let identity = AgentIdentityRecord::new(
            "v133-conflict-agent",
            AgentKind::Named,
            AgentVisibility::Public,
            AgentOwnership::SelfOwned,
            AgentProfilePreset::PublicNamed,
            None,
            None,
        );
        upsert_agent_identity_tx(&tx, &identity)?;
        let (msg_id, _, turn_id, _) = insert_sealed_upgrade_fixture(
            &tx,
            &identity.agent_id,
            identity.incarnation,
            "seed-conflict",
            false,
            true,
        )?;
        tx.execute(
            "INSERT OR REPLACE INTO runtime_metadata (key,value,created_at,updated_at)
             VALUES ('repair_retired_destructive_operation_turn_fingerprints',
                     '{\"repaired\":{\"input_evidence_current\":1,\"input_evidence_eligibility\":1,\"input_evidence_seed_recovery_current\":0}}',
                     '2026-11-29T00:00:00Z','2026-11-29T00:00:00Z')",
            [],
        )?;
        tx.commit()?;

        // Run v130, then mark msg_id as owned by a conflicting incarnation before v132.
        migrate_through(&mut db, 130)?;
        db.execute(
            "UPDATE messages SET identity_incarnation=99, input_evidence_revision=1 WHERE evidence_id=?1",
            [&msg_id],
        )?;
        migrate_through(&mut db, 132)?;

        // v133 reseals the capture and recovers turn_id, but must keep msg_id's tombstone intact.
        migrate_through(&mut db, 133)?;
        let msg_owner: Option<u64> = db.query_row(
            "SELECT identity_incarnation FROM messages WHERE evidence_id=?1",
            [&msg_id],
            |row| row.get(0),
        )?;
        assert_eq!(msg_owner, Some(99));
        let msg_tombstone: i64 = db.query_row(
            "SELECT COUNT(*) FROM input_evidence_prune_tombstones
             WHERE agent_id=?1 AND identity_incarnation=?2 AND family='message' AND record_id=?3",
            params![identity.agent_id, identity.incarnation, msg_id],
            |row| row.get(0),
        )?;
        assert_eq!(
            msg_tombstone, 1,
            "tombstone for canonical row owned by another incarnation must be preserved"
        );
        let turn_owner: Option<u64> = db.query_row(
            "SELECT identity_incarnation FROM turn_records WHERE turn_id=?1",
            [&turn_id],
            |row| row.get(0),
        )?;
        assert_eq!(turn_owner, Some(identity.incarnation));
        Ok(())
    }

    #[test]
    fn v133_rejects_first_import_capture_with_corrupted_reused_source_observation() -> Result<()> {
        let mut db = rusqlite::Connection::open_in_memory()?;
        start_v129_fixture(&mut db)?;
        let tx = db.transaction()?;
        let identity = AgentIdentityRecord::new(
            "v133-first-import-source-agent",
            AgentKind::Named,
            AgentVisibility::Public,
            AgentOwnership::SelfOwned,
            AgentProfilePreset::PublicNamed,
            None,
            None,
        );
        upsert_agent_identity_tx(&tx, &identity)?;
        let (msg_id, _, turn_id, _) = insert_sealed_upgrade_fixture(
            &tx,
            &identity.agent_id,
            identity.incarnation,
            "seed-first-import",
            false,
            false,
        )?;
        let checkpoint = bytes_digest(b"import-checkpoint");
        tx.execute(
            "INSERT INTO episode_continuity_imports (seed_id,roots_json,checkpoint_digest,captured_at)
             VALUES ('seed-first-import','{\"work_item_ids\":[]}',''||?1,'2026-11-28T00:00:00Z')",
            [&checkpoint],
        )?;
        // Store source observation under 'upgrade' phase with corrupted metadata_json.
        tx.execute(
            "INSERT INTO input_evidence_execution_seed_sources
               (seed_id,capture_phase,source_message_id,metadata_json,content_digest)
             VALUES ('seed-first-import','upgrade',?1,'{\"corrupted\":true}',?2)",
            params![msg_id, bytes_digest(b"{\"original\":true}")],
        )?;
        // Add a stale 'first_import' capture reusing the 'upgrade' source observation.
        tx.execute(
            "INSERT INTO input_evidence_eligibility
               (seed_id,capture_phase,family,record_id,fingerprint_json,mandatory)
             SELECT seed_id,'first_import',family,record_id,fingerprint_json,mandatory
             FROM input_evidence_eligibility
             WHERE seed_id='seed-first-import' AND capture_phase='upgrade' AND record_id IN (?1,?2)",
            params![msg_id, turn_id],
        )?;
        let stale_first_import = bytes_digest(b"stale-first-import-seal");
        tx.execute(
            "INSERT INTO input_evidence_captures
               (seed_id,capture_phase,policy_version,includes_tails,metadata_digest)
             VALUES ('seed-first-import','first_import',1,0,?1)",
            [&stale_first_import],
        )?;
        tx.execute(
            "INSERT OR REPLACE INTO runtime_metadata (key,value,created_at,updated_at)
             VALUES ('repair_retired_destructive_operation_turn_fingerprints',
                     '{\"repaired\":{\"input_evidence_current\":0,\"input_evidence_eligibility\":1,\"input_evidence_seed_recovery_current\":0}}',
                     '2026-11-29T00:00:00Z','2026-11-29T00:00:00Z')",
            [],
        )?;
        tx.commit()?;

        migrate_through(&mut db, 133)?;
        let seal_after: String = db.query_row(
            "SELECT metadata_digest FROM input_evidence_captures
             WHERE seed_id='seed-first-import' AND capture_phase='first_import'",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(
            seal_after, stale_first_import,
            "first_import capture with corrupted reused upgrade-phase source must not be resealed"
        );
        Ok(())
    }

    #[test]
    fn v132_recovers_hashless_legacy_tool_execution_without_false_tombstone() -> Result<()> {
        let mut db = rusqlite::Connection::open_in_memory()?;
        start_v129_fixture(&mut db)?;
        let tx = db.transaction()?;
        let identity = AgentIdentityRecord::new(
            "v132-hashless-tool-agent",
            AgentKind::Named,
            AgentVisibility::Public,
            AgentOwnership::SelfOwned,
            AgentProfilePreset::PublicNamed,
            None,
            None,
        );
        upsert_agent_identity_tx(&tx, &identity)?;
        let (msg_id, _, turn_id, _) = insert_sealed_upgrade_fixture(
            &tx,
            &identity.agent_id,
            identity.incarnation,
            "seed-hashless-tool",
            false,
            false,
        )?;
        let created = "2026-10-30T20:31:49.157Z";
        let tool_id = "tool-hashless-1";
        let tool_payload = serde_json::json!({
            "evidence_id": tool_id,
            "agent_id": identity.agent_id,
            "turn_id": turn_id,
            "tool_name": "ReadFile"
        })
        .to_string();
        let tool_digest = bytes_digest(tool_payload.as_bytes());
        tx.execute(
            "INSERT INTO tool_executions
               (evidence_id,agent_id,turn_id,message_id,created_at,kind,content_hash,payload_json)
             VALUES (?1,?2,?3,?4,?5,'tool_execution',NULL,?6)",
            params![
                tool_id,
                identity.agent_id,
                turn_id,
                msg_id,
                created,
                tool_payload
            ],
        )?;
        let tool_fp = serde_json::json!({
            "content_hash": null,
            "sequence": null,
            "turn_index": null,
            "created_at": created,
            "owner_kind": null,
            "owner_id": null,
            "revision_marker": "canonical_body",
            "payload_bytes": tool_payload.len(),
            "related_turn_id": null,
        })
        .to_string();
        tx.execute(
            "INSERT INTO input_evidence_eligibility
               (seed_id,capture_phase,family,record_id,fingerprint_json,mandatory)
             VALUES ('seed-hashless-tool','upgrade','tool_execution',?1,?2,1)",
            params![tool_id, tool_fp],
        )?;
        let resealed =
            compute_canonical_capture_digest_tx(&tx, "seed-hashless-tool", "upgrade", &[])?;
        tx.execute(
            "UPDATE input_evidence_captures SET metadata_digest=?1
             WHERE seed_id='seed-hashless-tool' AND capture_phase='upgrade'",
            [&resealed],
        )?;
        tx.execute(
            "INSERT INTO input_evidence_current
               (agent_id,identity_incarnation,family,record_id,revision,content_digest,
                fingerprint_json,availability,qualification,seed_id)
             VALUES (?1,?2,'tool_execution',?3,1,?4,?5,'present','legacy_prepared','seed-hashless-tool')",
            params![
                identity.agent_id,
                identity.incarnation,
                tool_id,
                tool_digest,
                tool_fp
            ],
        )?;
        tx.commit()?;

        // Run v130, then clear ownership to force v132 repair_history_tx to re-verify via captured_body_tx.
        migrate_through(&mut db, 130)?;
        db.execute(
            "UPDATE tool_executions SET identity_incarnation=NULL, input_evidence_revision=NULL WHERE evidence_id=?1",
            [tool_id],
        )?;
        migrate_through(&mut db, 132)?;

        let owner: Option<u64> = db.query_row(
            "SELECT identity_incarnation FROM tool_executions WHERE evidence_id=?1",
            [tool_id],
            |row| row.get(0),
        )?;
        assert_eq!(owner, Some(identity.incarnation));
        let tombstones: i64 = db.query_row(
            "SELECT COUNT(*) FROM input_evidence_prune_tombstones
             WHERE agent_id=?1 AND family='tool_execution' AND record_id=?2",
            params![identity.agent_id, tool_id],
            |row| row.get(0),
        )?;
        assert_eq!(tombstones, 0);
        Ok(())
    }

    #[test]
    fn v133_recovers_multi_phase_and_recovery_origin_records() -> Result<()> {
        let mut db = rusqlite::Connection::open_in_memory()?;
        start_v129_fixture(&mut db)?;
        let tx = db.transaction()?;
        let identity = AgentIdentityRecord::new(
            "v133-multiphase-agent",
            AgentKind::Named,
            AgentVisibility::Public,
            AgentOwnership::SelfOwned,
            AgentProfilePreset::PublicNamed,
            None,
            None,
        );
        upsert_agent_identity_tx(&tx, &identity)?;
        let (msg_id, _, turn_id, _) = insert_sealed_upgrade_fixture(
            &tx,
            &identity.agent_id,
            identity.incarnation,
            "seed-multi",
            false,
            true,
        )?;
        let created = "2026-10-30T20:31:49.157Z";
        let checkpoint = bytes_digest(b"multi-phase-checkpoint");
        tx.execute(
            "INSERT INTO episode_continuity_imports (seed_id,roots_json,checkpoint_digest,captured_at)
             VALUES ('seed-multi','{\"work_item_ids\":[]}',''||?1,?2)",
            params![checkpoint, created],
        )?;

        // Add a second message present ONLY in the valid 'first_import' phase.
        let fi_msg_id = "msg-first-import-only";
        let fi_payload = serde_json::json!({
            "id": fi_msg_id,
            "agent_id": identity.agent_id,
            "content": "from first_import"
        })
        .to_string();
        let fi_digest = bytes_digest(fi_payload.as_bytes());
        let fi_hash = format!("sha256:{fi_digest}");
        tx.execute(
            "INSERT INTO messages
               (evidence_id,message_id,agent_id,message_seq,created_at,kind,content_hash,payload_json)
             VALUES (?1,?1,?2,20,?3,'operator',?4,?5)",
            params![fi_msg_id, identity.agent_id, created, fi_hash, fi_payload],
        )?;
        let fi_fp = serde_json::json!({
            "content_hash": fi_hash,
            "sequence": 20,
            "turn_index": null,
            "created_at": created,
            "owner_kind": null,
            "owner_id": null,
            "revision_marker": "canonical_body",
            "payload_bytes": fi_payload.len(),
            "related_turn_id": null,
        })
        .to_string();
        tx.execute(
            "INSERT INTO input_evidence_eligibility
               (seed_id,capture_phase,family,record_id,fingerprint_json,mandatory)
             VALUES ('seed-multi','first_import','message',?1,?2,1)",
            params![fi_msg_id, fi_fp],
        )?;
        let fi_seal = compute_canonical_capture_digest_tx(&tx, "seed-multi", "first_import", &[])?;
        tx.execute(
            "INSERT INTO input_evidence_captures
               (seed_id,capture_phase,policy_version,includes_tails,metadata_digest)
             VALUES ('seed-multi','first_import',1,0,?1)",
            [&fi_seal],
        )?;
        tx.execute(
            "INSERT INTO input_evidence_current
               (agent_id,identity_incarnation,family,record_id,revision,content_digest,
                fingerprint_json,availability,qualification,seed_id)
             VALUES (?1,?2,'message',?3,1,?4,?5,'present','legacy_prepared','seed-multi')",
            params![
                identity.agent_id,
                identity.incarnation,
                fi_msg_id,
                fi_digest,
                fi_fp
            ],
        )?;

        // Add an Attempt in the stale 'upgrade' phase and a recovery_created Outcome
        // whose proof lives ONLY in input_evidence_seed_recovery_current.
        let attempt_id = "att-multi-1";
        let attempt_payload = serde_json::json!({
            "attempt_id": attempt_id,
            "agent_id": identity.agent_id,
            "admitted_at": created
        })
        .to_string();
        let attempt_digest = bytes_digest(attempt_payload.as_bytes());
        tx.execute(
            "INSERT INTO execution_protocol_attempts
               (agent_id,attempt_id,lifecycle_state,source_identity_json,source_generation,payload_json)
             VALUES (?1,?2,'settled','{}',1,?3)",
            params![identity.agent_id, attempt_id, attempt_payload],
        )?;
        let attempt_fp = serde_json::json!({
            "content_hash": null,
            "sequence": null,
            "turn_index": null,
            "created_at": created,
            "owner_kind": null,
            "owner_id": null,
            "revision_marker": "settled:1::",
            "payload_bytes": attempt_payload.len(),
            "related_turn_id": null,
            "frozen_payload_digest": attempt_digest,
        })
        .to_string();
        tx.execute(
            "INSERT INTO input_evidence_eligibility
               (seed_id,capture_phase,family,record_id,fingerprint_json,mandatory)
             VALUES ('seed-multi','upgrade','attempt',?1,?2,1)",
            params![attempt_id, attempt_fp],
        )?;

        let outcome_id = "out-recovery-1";
        let outcome_payload = serde_json::json!({
            "outcome_id": outcome_id,
            "attempt_id": attempt_id,
            "created_at": created
        })
        .to_string();
        let outcome_digest = bytes_digest(outcome_payload.as_bytes());
        tx.execute(
            "INSERT INTO execution_protocol_outcomes
               (agent_id,outcome_id,attempt_id,payload_json)
             VALUES (?1,?2,?3,?4)",
            params![identity.agent_id, outcome_id, attempt_id, outcome_payload],
        )?;
        let cmd_hash = bytes_digest(b"recovery-cmd");
        tx.execute(
            "INSERT INTO execution_protocol_command_results
               (agent_id,command_kind,command_identity,payload_hash,references_json,created_at)
             VALUES (?1,'record_outcome','cmd-1',?2,'{}',?3)",
            params![identity.agent_id, cmd_hash, created],
        )?;
        let outcome_fp_current = serde_json::json!({
            "content_hash": null,
            "sequence": null,
            "turn_index": null,
            "created_at": created,
            "owner_kind": null,
            "owner_id": null,
            "revision_marker": attempt_id,
            "payload_bytes": outcome_payload.len(),
            "related_turn_id": null,
        })
        .to_string();
        let outcome_fp_recovery = serde_json::json!({
            "content_hash": null,
            "sequence": null,
            "turn_index": null,
            "created_at": created,
            "owner_kind": null,
            "owner_id": null,
            "revision_marker": attempt_id,
            "payload_bytes": outcome_payload.len(),
            "related_turn_id": null,
            "frozen_payload_digest": outcome_digest,
        })
        .to_string();
        tx.execute(
            "INSERT INTO input_evidence_seed_recovery_current
               (seed_id,family,record_id,revision,fingerprint_json,
                origin_kind,origin_attempt_id,command_kind,command_identity,command_hash)
             VALUES ('seed-multi','outcome',?1,1,?2,'recovery_created',?3,'record_outcome','cmd-1',?4)",
            params![
                outcome_id,
                outcome_fp_recovery,
                attempt_id,
                cmd_hash
            ],
        )?;
        tx.execute(
            "INSERT INTO input_evidence_current
               (agent_id,identity_incarnation,family,record_id,revision,content_digest,
                fingerprint_json,availability,qualification,seed_id)
             VALUES (?1,?2,'outcome',?3,1,?4,?5,'present','legacy_prepared','seed-multi')",
            params![
                identity.agent_id,
                identity.incarnation,
                outcome_id,
                outcome_digest,
                outcome_fp_current
            ],
        )?;
        tx.execute(
            "INSERT OR REPLACE INTO runtime_metadata (key,value,created_at,updated_at)
             VALUES ('repair_retired_destructive_operation_turn_fingerprints',
                     '{\"repaired\":{\"input_evidence_current\":1,\"input_evidence_eligibility\":1,\"input_evidence_seed_recovery_current\":0}}',
                     '2026-11-29T00:00:00Z','2026-11-29T00:00:00Z')",
            [],
        )?;
        tx.commit()?;

        migrate_through(&mut db, 132)?;
        migrate_through(&mut db, 133)?;

        for (table, key, id) in [
            ("messages", "evidence_id", msg_id.as_str()),
            ("messages", "evidence_id", fi_msg_id),
            ("turn_records", "turn_id", turn_id.as_str()),
            ("execution_protocol_attempts", "attempt_id", attempt_id),
            ("execution_protocol_outcomes", "outcome_id", outcome_id),
        ] {
            let owner: Option<u64> = db.query_row(
                &format!("SELECT identity_incarnation FROM {table} WHERE {key}=?1"),
                [id],
                |row| row.get(0),
            )?;
            assert_eq!(owner, Some(identity.incarnation), "{table}:{id}");
        }
        let tombstones: i64 = db.query_row(
            "SELECT COUNT(*) FROM input_evidence_prune_tombstones WHERE agent_id=?1",
            [&identity.agent_id],
            |row| row.get(0),
        )?;
        assert_eq!(tombstones, 0);
        Ok(())
    }
}
