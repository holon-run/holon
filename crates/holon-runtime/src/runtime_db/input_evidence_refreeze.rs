//! Byte-verified, same-transaction input-evidence re-freeze for offline
//! repairs (#4699).
//!
//! A repair that rewrites a record's stored payload also has to advance the
//! frozen input-evidence proofs, or admission recomputes the fingerprint,
//! misses the frozen set, and fails closed with `ProjectionChanged` — the
//! post-repair agent quarantine this module exists to prevent. The contract
//! mirrors the v119 `refresh_retired_work_item_input_evidence` migration:
//! a frozen proof advances only when its stored bytes are exactly the
//! pre-repair proof (Current: plus the pre-repair body digest in its
//! dedicated column; fixed seeds: plus `frozen_payload_digest`); every
//! other row in scope stays untouched and fail-closed. The update runs in
//! the repair's own transaction, so a rejected repair never leaves a
//! half-refreshed evidence set.
//!
//! The refreeze itself is family-agnostic: #4699 feeds it `work_execution`
//! proofs, and a future turn-family repair (#4675) can reuse the same
//! contract with turn fingerprints.
//! #4675 Part 1 feeds it `turn` proofs right after terminalization writes
//! `$.terminal`, keeping the frozen seed-membership evidence in sync with
//! the finished turn body.

use anyhow::Result;
use rusqlite::{params, Connection};
use serde::Serialize;

use super::{bytes_digest, Fingerprint};

/// One record's proof basis as admission recomputes it: the fingerprint
/// plus the payload digest Current rows store in a dedicated column. The
/// fingerprint stays private to this module tree; callers pass proofs
/// through and never construct them by hand.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RecordProof {
    fingerprint: Fingerprint,
    pub(crate) payload_digest: String,
}

/// Read-only drift digests for a record the repair is about to rewrite.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct InputEvidenceDrift {
    pub(crate) pre_repair_digest: String,
    pub(crate) post_repair_digest: String,
}

/// Per-table outcome of a byte-verified re-freeze.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct InputEvidenceRefreezeTable {
    /// Rows in repair scope (Current: `present` rows for the record).
    pub candidates: usize,
    /// Rows whose stored proof matched the pre-repair proof exactly and
    /// advanced to the post-rewrite proof.
    pub refreshed: usize,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct InputEvidenceRefreezeCounts {
    pub current: InputEvidenceRefreezeTable,
    pub eligibility: InputEvidenceRefreezeTable,
    pub seed_recovery: InputEvidenceRefreezeTable,
}

/// `work_execution` fingerprint of one registration row, byte-identical to
/// what admission recomputes from the same columns. Pinned against
/// `fingerprint_on` by tests.
fn work_execution_fingerprint(
    source_revision: i64,
    generation: i64,
    lifecycle_state: &str,
    payload_bytes: usize,
) -> Fingerprint {
    Fingerprint {
        content_hash: None,
        sequence: None,
        turn_index: None,
        created_at: String::new(),
        owner_kind: None,
        owner_id: None,
        revision_marker: format!("{source_revision}:{generation}:{lifecycle_state}"),
        payload_bytes,
        related_turn_id: None,
        frozen_payload_digest: None,
    }
}

fn work_execution_row_on(
    connection: &Connection,
    agent_id: &str,
    work_item_id: &str,
) -> Result<Option<(i64, i64, String, String)>> {
    use rusqlite::OptionalExtension;
    Ok(connection
        .query_row(
            "SELECT source_revision, generation, lifecycle_state, payload_json
             FROM execution_protocol_work_items
             WHERE agent_id = ?1 AND work_item_id = ?2",
            params![agent_id, work_item_id],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                ))
            },
        )
        .optional()?)
}

/// Live proof of one work-item registration row as stored right now.
pub(crate) fn work_execution_proof_on(
    connection: &Connection,
    agent_id: &str,
    work_item_id: &str,
) -> Result<Option<RecordProof>> {
    let Some((source_revision, generation, lifecycle_state, payload)) =
        work_execution_row_on(connection, agent_id, work_item_id)?
    else {
        return Ok(None);
    };
    Ok(Some(RecordProof {
        fingerprint: work_execution_fingerprint(
            source_revision,
            generation,
            lifecycle_state.as_str(),
            payload.len(),
        ),
        payload_digest: bytes_digest(payload.as_bytes()),
    }))
}

/// Dry-run drift digests for one `work_execution` registration the repair
/// is about to rewrite: the digest of the stored payload plus the digest
/// the rewrite will produce. `rewritten_payload` is the re-serialized
/// record exactly as the apply path persists it, so the prediction and
/// the apply agree on bytes.
pub(crate) fn work_execution_drift_on(
    connection: &Connection,
    agent_id: &str,
    work_item_id: &str,
    rewritten_payload: &str,
) -> Result<Option<InputEvidenceDrift>> {
    let Some((_, _, _, payload)) = work_execution_row_on(connection, agent_id, work_item_id)?
    else {
        return Ok(None);
    };
    Ok(Some(InputEvidenceDrift {
        pre_repair_digest: bytes_digest(payload.as_bytes()),
        post_repair_digest: bytes_digest(rewritten_payload.as_bytes()),
    }))
}

/// `turn` fingerprint of one `turn_records` row, byte-identical to what
/// admission recomputes for the same columns. Pinned against
/// `fingerprint_on` by tests.
fn turn_fingerprint(
    turn_index: Option<u64>,
    created_at: &str,
    owner_kind: Option<&str>,
    owner_id: Option<&str>,
    payload_bytes: usize,
) -> Fingerprint {
    Fingerprint {
        content_hash: None,
        sequence: None,
        turn_index,
        created_at: created_at.to_owned(),
        owner_kind: owner_kind.map(str::to_owned),
        owner_id: owner_id.map(str::to_owned),
        revision_marker: "canonical_body".to_owned(),
        payload_bytes,
        related_turn_id: None,
        frozen_payload_digest: None,
    }
}

fn turn_row_on(
    connection: &Connection,
    turn_id: &str,
) -> Result<Option<(i64, String, Option<String>, Option<String>, String)>> {
    use rusqlite::OptionalExtension;
    Ok(connection
        .query_row(
            "SELECT turn_index, created_at, owner_kind, owner_id, payload_json
             FROM turn_records WHERE turn_id = ?1",
            params![turn_id],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, String>(4)?,
                ))
            },
        )
        .optional()?)
}

/// #4675 Part 1: re-freeze `turn` input-evidence proofs right after
/// terminalization writes `$.terminal` into the turn body, in the settlement
/// transaction.
///
/// The stored body differs from the frozen proof by exactly the terminal
/// write, so the pre-rewrite proof is recomputed as the stored body with
/// `$.terminal` stripped plus the row's fingerprint metadata. The re-freeze
/// is all-or-nothing across the whole membership: every in-scope proof must
/// byte-match that pre-rewrite shape before any row advances, so metadata
/// drift, a smuggled non-terminal rewrite, or a missing terminal key leaves
/// the entire evidence set untouched and admission keeps failing closed.
/// Returns `None` when the row or its terminal key is absent, so idempotent
/// replays of an already-terminal row never re-enter this path.
pub(crate) fn refreeze_turn_terminalization_tx(
    tx: &Connection,
    agent_id: &str,
    turn_id: &str,
) -> Result<Option<InputEvidenceRefreezeCounts>> {
    use rusqlite::OptionalExtension;
    // Pre-evidence schemas (migration harness fixtures and legacy partial
    // states) have nothing to re-freeze; the settlement hook stays a no-op
    // there instead of failing the write.
    for table in [
        "input_evidence_current",
        "input_evidence_eligibility",
        "input_evidence_seed_recovery_current",
        "episode_continuity_seeds",
    ] {
        if !table_exists(tx, table)? {
            return Ok(None);
        }
    }
    let Some((turn_index, created_at, owner_kind, owner_id, payload)) = turn_row_on(tx, turn_id)?
    else {
        return Ok(None);
    };
    // SQLite re-serializes the stored payload compactly, byte-identical to
    // the serde encoding the capture froze, so the stripped digest is exact.
    let stripped: Option<String> = tx
        .query_row(
            "SELECT CASE WHEN json_valid(payload_json)
                              AND json_extract(payload_json, '$.terminal') IS NOT NULL
                         THEN json_remove(payload_json, '$.terminal') END
             FROM turn_records WHERE turn_id = ?1",
            params![turn_id],
            |row| row.get(0),
        )
        .optional()?
        .flatten();
    let Some(stripped) = stripped else {
        return Ok(None);
    };
    let turn_index = u64::try_from(turn_index).ok();
    let pre_rewrite = RecordProof {
        fingerprint: turn_fingerprint(
            turn_index,
            &created_at,
            owner_kind.as_deref(),
            owner_id.as_deref(),
            stripped.len(),
        ),
        payload_digest: bytes_digest(stripped.as_bytes()),
    };
    let post_rewrite = RecordProof {
        fingerprint: turn_fingerprint(
            turn_index,
            &created_at,
            owner_kind.as_deref(),
            owner_id.as_deref(),
            payload.len(),
        ),
        payload_digest: bytes_digest(payload.as_bytes()),
    };
    // #4675 atomicity: the settlement re-freeze is all-or-nothing across the
    // whole turn membership (three tables, every seed and capture phase).
    // One member whose stored proof does not byte-match the pre-terminal
    // shape means the body is not verifiably the frozen body plus the
    // terminal write, so no row advances at all; admission keeps failing
    // closed and the v124 migration classifies such rows on its own
    // per-row predicate instead of the settlement legalizing a partial
    // repair.
    let (counts, membership_matches) =
        verify_input_evidence_membership_tx(tx, agent_id, "turn", turn_id, &pre_rewrite)?;
    if !membership_matches {
        return Ok(Some(counts));
    }
    let counts =
        refreeze_input_evidence_tx(tx, agent_id, "turn", turn_id, &pre_rewrite, &post_rewrite)?;
    // The Current alias is the resident layer's revision anchor: a refreshed
    // body must advance the alias revision, or the next commit of the same
    // body reads as "same revision, different evidence". The #4699
    // offline-repair helper deliberately leaves the revision alone
    // (quarantined agents have no resident projection); the live settlement
    // path cannot, so the bump rides the same transaction, CAS-guarded to
    // exactly the rows the re-freeze refreshed.
    let bumped = tx.execute(
        "UPDATE input_evidence_current
         SET revision = revision + 1
         WHERE agent_id = ?1 AND family = ?2 AND record_id = ?3
           AND availability = 'present'
           AND fingerprint_json = ?4 AND content_digest = ?5",
        params![
            agent_id,
            "turn",
            turn_id,
            serde_json::to_string(&post_rewrite.fingerprint)?,
            post_rewrite.payload_digest
        ],
    )?;
    anyhow::ensure!(
        bumped == counts.current.refreshed,
        "turn terminalization re-freeze revision bump touched {bumped} rows, expected {}",
        counts.current.refreshed
    );
    Ok(Some(counts))
}

fn table_exists(connection: &Connection, name: &str) -> Result<bool> {
    let count = connection.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
        params![name],
        |row| row.get::<_, i64>(0),
    )?;
    Ok(count > 0)
}

/// #4675 Part 1 atomicity gate: byte-match every in-scope frozen proof for
/// the record against the pre-rewrite proof — mirroring
/// `refreeze_input_evidence_tx`'s per-row verification without updating
/// anything — and report whether the WHOLE membership matches. The turn
/// settlement path re-freezes only when every member row verifies, so one
/// drifted row (tampered metadata, smuggled rewrite) leaves the entire
/// evidence set untouched.
fn verify_input_evidence_membership_tx(
    tx: &Connection,
    agent_id: &str,
    family: &str,
    record_id: &str,
    pre_repair: &RecordProof,
) -> Result<(InputEvidenceRefreezeCounts, bool)> {
    let mut counts = InputEvidenceRefreezeCounts::default();
    let mut membership_matches = true;
    // Current rows keep the body digest in a dedicated column.
    let mut current_rows = tx.prepare(
        "SELECT fingerprint_json, content_digest FROM input_evidence_current
         WHERE agent_id = ?1 AND family = ?2 AND record_id = ?3
           AND availability = 'present'",
    )?;
    let current_proofs = current_rows
        .query_map(params![agent_id, family, record_id], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(current_rows);
    for (stored_fingerprint, stored_digest) in current_proofs {
        counts.current.candidates += 1;
        let row_matches = serde_json::from_str::<Fingerprint>(&stored_fingerprint)
            .map(|stored| {
                stored == pre_repair.fingerprint
                    && stored_digest.as_deref() == Some(pre_repair.payload_digest.as_str())
            })
            .unwrap_or(false);
        membership_matches &= row_matches;
    }
    // Fixed seed proofs freeze the body digest inside the fingerprint JSON.
    let seed_pre_repair = Fingerprint {
        frozen_payload_digest: Some(pre_repair.payload_digest.clone()),
        ..pre_repair.fingerprint.clone()
    };
    let seed_scope = "family = ?2 AND record_id = ?3
                      AND seed_id IN (SELECT seed_id FROM episode_continuity_seeds
                                      WHERE agent_id = ?1)";
    for (table, counter) in [
        ("input_evidence_eligibility", &mut counts.eligibility),
        (
            "input_evidence_seed_recovery_current",
            &mut counts.seed_recovery,
        ),
    ] {
        let mut rows = tx.prepare(&format!(
            "SELECT fingerprint_json FROM {table} WHERE {seed_scope}"
        ))?;
        let proofs = rows
            .query_map(params![agent_id, family, record_id], |row| {
                row.get::<_, String>(0)
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        drop(rows);
        for stored_fingerprint in proofs {
            counter.candidates += 1;
            let row_matches = serde_json::from_str::<Fingerprint>(&stored_fingerprint)
                .map(|stored| stored == seed_pre_repair)
                .unwrap_or(false);
            membership_matches &= row_matches;
        }
    }
    Ok((counts, membership_matches))
}

/// Advance frozen input-evidence proofs to the post-rewrite proof, in the
/// caller's transaction, byte-verified against the pre-repair proof.
///
/// - Current rows advance when `content_digest` equals the pre-repair
///   digest and the stored fingerprint parses equal to the pre-repair
///   fingerprint; `revision`, `qualification`, `seed_id`, and pruned rows
///   are untouched (v119 shape).
/// - Fixed seed proofs (`input_evidence_eligibility` and
///   `input_evidence_seed_recovery_current`) advance when the stored proof
///   parses equal to the pre-repair fingerprint with
///   `frozen_payload_digest` set to the pre-repair digest.
///
/// Every other row in scope stays untouched so admission keeps failing
/// closed instead of being blindly legalized; the counts make that
/// visible to the repair report.
pub(crate) fn refreeze_input_evidence_tx(
    tx: &Connection,
    agent_id: &str,
    family: &str,
    record_id: &str,
    pre_repair: &RecordProof,
    post_rewrite: &RecordProof,
) -> Result<InputEvidenceRefreezeCounts> {
    let mut counts = InputEvidenceRefreezeCounts::default();
    // Current keeps the body digest in a dedicated column and never embeds
    // it in the fingerprint JSON.
    let new_fingerprint_json = serde_json::to_string(&post_rewrite.fingerprint)?;
    let mut current_rows = tx.prepare(
        "SELECT fingerprint_json, content_digest FROM input_evidence_current
         WHERE agent_id = ?1 AND family = ?2 AND record_id = ?3
           AND availability = 'present'",
    )?;
    let current_proofs = current_rows
        .query_map(params![agent_id, family, record_id], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(current_rows);
    for (stored_fingerprint, stored_digest) in current_proofs {
        counts.current.candidates += 1;
        let Ok(stored) = serde_json::from_str::<Fingerprint>(&stored_fingerprint) else {
            continue;
        };
        if stored != pre_repair.fingerprint
            || stored_digest.as_deref() != Some(pre_repair.payload_digest.as_str())
        {
            continue;
        }
        let refreshed = tx.execute(
            "UPDATE input_evidence_current
             SET fingerprint_json = ?4, content_digest = ?5
             WHERE agent_id = ?1 AND family = ?2 AND record_id = ?3
               AND availability = 'present'
               AND fingerprint_json = ?6 AND content_digest = ?7",
            params![
                agent_id,
                family,
                record_id,
                new_fingerprint_json,
                post_rewrite.payload_digest,
                stored_fingerprint,
                pre_repair.payload_digest
            ],
        )?;
        counts.current.refreshed += refreshed;
    }
    // Fixed seed proofs freeze the body digest inside the fingerprint JSON.
    let seed_pre_repair = Fingerprint {
        frozen_payload_digest: Some(pre_repair.payload_digest.clone()),
        ..pre_repair.fingerprint.clone()
    };
    let seed_post_rewrite = Fingerprint {
        frozen_payload_digest: Some(post_rewrite.payload_digest.clone()),
        ..post_rewrite.fingerprint.clone()
    };
    let seed_post_rewrite_json = serde_json::to_string(&seed_post_rewrite)?;
    let seed_scope = "family = ?2 AND record_id = ?3
                      AND seed_id IN (SELECT seed_id FROM episode_continuity_seeds
                                      WHERE agent_id = ?1)";
    for (table, counter) in [
        ("input_evidence_eligibility", &mut counts.eligibility),
        (
            "input_evidence_seed_recovery_current",
            &mut counts.seed_recovery,
        ),
    ] {
        let mut rows = tx.prepare(&format!(
            "SELECT fingerprint_json FROM {table} WHERE {seed_scope}"
        ))?;
        let proofs = rows
            .query_map(params![agent_id, family, record_id], |row| {
                row.get::<_, String>(0)
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        drop(rows);
        for stored_fingerprint in proofs {
            counter.candidates += 1;
            let Ok(stored) = serde_json::from_str::<Fingerprint>(&stored_fingerprint) else {
                continue;
            };
            if stored != seed_pre_repair {
                continue;
            }
            let refreshed = tx.execute(
                &format!(
                    "UPDATE {table} SET fingerprint_json = ?4
                          WHERE {seed_scope} AND fingerprint_json = ?5"
                ),
                params![
                    agent_id,
                    family,
                    record_id,
                    seed_post_rewrite_json,
                    stored_fingerprint
                ],
            )?;
            counter.refreshed += refreshed;
        }
    }
    Ok(counts)
}

#[cfg(holon_lib_test_shard = "b")]
#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime_db::RuntimeDb;

    /// The repair's proof basis must be byte-identical to what admission
    /// recomputes for the same row, or the re-freeze would advance proofs
    /// admission never checks against.
    #[test]
    fn work_execution_proof_matches_admission_recomputation() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = RuntimeDb::open_and_migrate(
            dir.path().join("runtime.sqlite"),
            dir.path().join("runtime.lock"),
        )?;
        let payload = r#"{"source_revision":3,"state":{"state":"waiting","generation":2,"wait":{"wait_id":"wait-proof"}}}"#;
        db.transaction(|tx| {
            tx.execute(
                "INSERT INTO execution_protocol_partitions VALUES('agent-a','2026-11-29')",
                [],
            )?;
            tx.execute(
                "INSERT INTO execution_protocol_work_items
                 VALUES('agent-a','work-proof',3,2,'waiting',?1)",
                params![payload],
            )?;
            let key = super::super::Key::new(super::super::Family::WorkExecution, "work-proof");
            let admitted = super::super::fingerprint_on(tx, "agent-a", &key)?.unwrap();
            let proof = work_execution_proof_on(tx, "agent-a", "work-proof")?.unwrap();
            assert_eq!(proof.fingerprint, admitted);
            assert_eq!(proof.payload_digest, bytes_digest(payload.as_bytes()));
            assert!(work_execution_proof_on(tx, "agent-a", "absent")?.is_none());
            Ok(())
        })
    }
}
