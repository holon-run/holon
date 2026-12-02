//! v125 consumes the retired v113 WorkExecution marker once, without changing
//! any canonical bytes, content revision, membership, or recovery proof.

use super::{fingerprint_on, legacy_recovery, payload_on, Family, Fingerprint, Key};
use crate::runtime_db::context_inputs::ContextDurableRead;
use anyhow::{ensure, Result};
use rusqlite::{params, Transaction};

const SCOPED_CURRENT: &str = "
    SELECT p.rowid,p.agent_id,p.identity_incarnation,p.seed_id,p.record_id,
           p.fingerprint_json,p.content_digest
    FROM input_evidence_current p
    WHERE p.rowid>?1 AND p.family='work_execution' AND p.availability='present'
      AND p.attempt_turn_proof_json IS NULL
      AND (p.seed_id IS NULL OR EXISTS(
        SELECT 1 FROM episode_continuity_seeds s WHERE s.seed_id=p.seed_id
          AND s.agent_id=p.agent_id
          AND (s.identity_incarnation IS NULL OR s.identity_incarnation=p.identity_incarnation)))
      AND p.fingerprint_json GLOB '*:needs_repair*'
    ORDER BY p.rowid LIMIT 128";

// An explicit unbound seed may still be legally bound later. Do not bind it
// here; reject conflicting binding evidence and leave all online scope checks.
const FIXED_SCOPE: &str = "
    AND NOT EXISTS(
      SELECT 1 FROM agent_episode_continuity b WHERE b.seed_id=s.seed_id
        AND (b.agent_id<>s.agent_id OR
             (s.identity_incarnation IS NOT NULL AND b.identity_incarnation<>s.identity_incarnation)))
    AND p.fingerprint_json GLOB '*:needs_repair*'
    ORDER BY p.rowid LIMIT 128";

pub(in crate::runtime_db) fn normalize_tx(tx: &Transaction<'_>) -> Result<()> {
    let mut normalized = 0usize;
    for (table, change, fixed) in [
        (
            "input_evidence_current",
            "fingerprint_json=json_set(fingerprint_json,'$.revision_marker',?2)",
            false,
        ),
        (
            "input_evidence_eligibility",
            "fingerprint_json=json_set(fingerprint_json,'$.revision_marker',?2)",
            true,
        ),
        (
            "input_evidence_seed_recovery_current",
            "fingerprint_json=json_set(fingerprint_json,'$.revision_marker',?2)",
            true,
        ),
    ] {
        let query = if fixed {
            format!(
                "SELECT p.rowid,s.agent_id,s.identity_incarnation,s.seed_id,p.record_id,
                        p.fingerprint_json,NULL
                 FROM {table} p JOIN episode_continuity_seeds s ON s.seed_id=p.seed_id
                 WHERE p.rowid>?1 AND p.family='work_execution' {FIXED_SCOPE}"
            )
        } else {
            SCOPED_CURRENT.to_owned()
        };
        let mut read = tx.prepare(&query)?;
        let mut update = tx.prepare(&format!("UPDATE {table} SET {change} WHERE rowid=?1"))?;
        let mut last = i64::MIN;
        loop {
            // Finish scanning each page before updating the same table.
            let rows = read
                .query_map([last], |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, Option<u64>>(2)?,
                        row.get::<_, Option<String>>(3)?,
                        row.get::<_, String>(4)?,
                        row.get::<_, String>(5)?,
                        row.get::<_, Option<String>>(6)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            if rows.is_empty() {
                break;
            }
            for (rowid, agent, incarnation, seed, id, proof, digest) in rows {
                last = rowid;
                let Ok(mut frozen) = serde_json::from_str::<Fingerprint>(&proof) else {
                    continue;
                };
                let key = Key::new(Family::WorkExecution, id);
                let Some(current) = fingerprint_on(tx, &agent, &key)? else {
                    continue;
                };
                let Some(prefix) = current.revision_marker.strip_suffix(":paused") else {
                    continue;
                };
                if frozen.revision_marker.strip_suffix(":needs_repair") != Some(prefix) {
                    continue;
                }
                frozen.revision_marker.clone_from(&current.revision_marker);
                let expected = if fixed {
                    if !frozen.same_metadata(&current) {
                        continue;
                    }
                    frozen.frozen_payload_digest
                } else {
                    if frozen != current {
                        continue;
                    }
                    digest
                };
                let Some(expected) = expected else { continue };
                if let Some(incarnation) = incarnation {
                    if !ContextDurableRead::new(tx, &agent)
                        .identity_fact()?
                        .is_some_and(|identity| identity.incarnation == incarnation)
                    {
                        continue;
                    }
                }
                if table == "input_evidence_seed_recovery_current" {
                    let seed = seed.as_deref().expect("fixed proof is joined to its seed");
                    if let Err(error) = legacy_recovery::validate_seed_overlay_on(tx, seed, &key) {
                        if error.downcast_ref::<rusqlite::Error>().is_some() {
                            return Err(error);
                        }
                        continue;
                    }
                }
                let Some(payload) = payload_on(tx, &agent, &key)? else {
                    continue;
                };
                if super::bytes_digest(payload.as_bytes()) != expected
                    || !holon_storage::execution::is_v113_work_item_payload(
                        &payload,
                        &current.revision_marker,
                    )
                {
                    continue;
                }
                ensure!(
                    update.execute(params![rowid, current.revision_marker])? == 1,
                    "v113 WorkExecution proof disappeared during migration"
                );
                normalized += 1;
            }
        }
    }
    tracing::info!(normalized, "normalized v113 WorkExecution proofs");
    Ok(())
}
