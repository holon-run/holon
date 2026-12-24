//! Execution Work observations derived from canonical ownership and tombstones.
use super::*;
use crate::runtime::resident_input_evidence::{ExecutionWorkObservation, ExecutionWorkPresence};

fn decode(presence: &str) -> Result<ExecutionWorkPresence> {
    Ok(match presence {
        "present" => ExecutionWorkPresence::Present,
        "absent" => ExecutionWorkPresence::Absent,
        "pruned" => ExecutionWorkPresence::Pruned,
        _ => anyhow::bail!("invalid execution Work presence"),
    })
}
fn encode(presence: ExecutionWorkPresence) -> &'static str {
    match presence {
        ExecutionWorkPresence::Present => "present",
        ExecutionWorkPresence::Absent => "absent",
        ExecutionWorkPresence::Pruned => "pruned",
    }
}
fn actual_exists(tx: &Transaction<'_>, agent: &str, id: &str) -> Result<bool> {
    Ok(tx.query_row("SELECT EXISTS(SELECT 1 FROM execution_protocol_work_items WHERE agent_id=?1 AND work_item_id=?2)",params![agent,id],|r|r.get(0))?)
}
fn message_work_ids(
    tx: &Transaction<'_>,
    agent: &str,
    messages: impl Iterator<Item = String>,
    ids: &mut BTreeSet<String>,
) -> Result<()> {
    for id in messages {
        let work:Option<String>=tx.query_row("SELECT json_extract(payload_json,'$.work_item_id') FROM messages WHERE agent_id=?1 AND message_id=?2",params![agent,id],|r|r.get(0)).optional()?.flatten();
        if let Some(work) = work {
            ensure!(
                work.len() <= 4096,
                "execution Work ID exceeds metadata bound"
            );
            ids.insert(work);
        }
    }
    Ok(())
}
/// Fixed capture only: roots_work are the original live Work IDs in the sealed
/// seed roots, rather than a new scan of historical WorkExecution rows.
pub(super) fn capture_seed_tx(
    tx: &Transaction<'_>,
    seed: &str,
    phase: &str,
    agent: &str,
    mandatory: &BTreeSet<Key>,
    roots_work: &BTreeSet<String>,
) -> Result<(BTreeSet<Key>, String, usize, usize)> {
    let mut ids = roots_work.clone();
    ids.extend(
        mandatory
            .iter()
            .filter(|x| x.family == Family::WorkExecution)
            .map(|x| x.id.clone()),
    );
    message_work_ids(
        tx,
        agent,
        mandatory
            .iter()
            .filter(|x| x.family == Family::Message)
            .map(|x| x.id.clone()),
        &mut ids,
    )?;
    let mut positive = BTreeSet::new();
    let mut manifest = Vec::new();
    let mut bytes = 0usize;
    for id in ids {
        ensure!(id.len() <= 4096, "execution Work ID exceeds metadata bound");
        let prior:Option<String>=tx.query_row("SELECT presence FROM input_evidence_execution_seed_work WHERE seed_id=?1 AND work_item_id=?2",params![seed,id],|r|r.get(0)).optional()?;
        let presence = match prior {
            Some(p) => decode(&p)?,
            None => {
                let p = if actual_exists(tx, agent, &id)? {
                    ExecutionWorkPresence::Present
                } else {
                    ExecutionWorkPresence::Absent
                };
                tx.execute("INSERT INTO input_evidence_execution_seed_work(seed_id,work_item_id,capture_phase,presence) VALUES(?1,?2,?3,?4)",params![seed,id,phase,encode(p)])?;
                p
            }
        };
        let stored: String = tx.query_row("SELECT presence FROM input_evidence_execution_seed_work WHERE seed_id=?1 AND work_item_id=?2", params![seed,id], |r| r.get(0))?;
        ensure!(
            decode(&stored)? == presence,
            "fixed Work observation exact readback mismatch"
        );
        if presence == ExecutionWorkPresence::Present {
            positive.insert(Key::new(Family::WorkExecution, &id));
        }
        bytes = bytes.saturating_add(id.len() + 128);

        manifest.push((id, encode(presence)));
    }
    let (stored_count, stored_bytes): (i64, i64) = tx.query_row("SELECT COUNT(*),COALESCE(SUM(length(CAST(work_item_id AS BLOB))+128),0) FROM input_evidence_execution_seed_work WHERE seed_id=?1", [seed], |r| Ok((r.get(0)?,r.get(1)?)))?;

    Ok((
        positive,
        bytes_digest(&serde_json::to_vec(&manifest)?),
        usize::try_from(stored_count)?,
        usize::try_from(stored_bytes)?,
    ))
}
fn canonical_observation(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    id: &str,
) -> Result<Option<ExecutionWorkObservation>> {
    ensure!(id.len() <= 4096, "execution Work ID exceeds metadata bound");
    let key = Key::new(Family::WorkExecution, id);
    if let Some(revision) = canonical_input::prune_revision_on(tx, scope, &key)? {
        return Ok(Some(ExecutionWorkObservation {
            revision,
            presence: ExecutionWorkPresence::Pruned,
        }));
    }
    if let Some(revision) = canonical_input::revision_on(tx, scope, &key)? {
        return Ok(Some(ExecutionWorkObservation {
            revision,
            presence: ExecutionWorkPresence::Present,
        }));
    }
    // An unowned canonical row is not ours to interpret as either present or
    // absent. Only actual SQL absence permits creating a new execution row.
    Ok(
        (!actual_exists(tx, &scope.agent_id, id)?).then_some(ExecutionWorkObservation {
            revision: 0,
            presence: ExecutionWorkPresence::Absent,
        }),
    )
}

pub(super) fn load_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    _binding: &Binding,
    mandatory: &BTreeSet<Key>,
    sources: &BTreeSet<String>,
) -> Result<BTreeMap<String, ExecutionWorkObservation>> {
    let mut ids = mandatory
        .iter()
        .filter(|x| x.family == Family::WorkExecution)
        .map(|x| x.id.clone())
        .collect::<BTreeSet<_>>();
    for id in sources {
        let work: Option<String> = tx
            .query_row(
                "SELECT json_extract(payload_json,'$.work_item_id') FROM messages
             WHERE agent_id=?1 AND identity_incarnation=?2 AND evidence_id=?3
               AND input_evidence_revision IS NOT NULL",
                params![scope.agent_id, scope.identity_incarnation, id],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        if let Some(work) = work {
            ids.insert(work);
        }
    }
    let mut result = BTreeMap::new();
    for id in ids {
        if let Some(value) = canonical_observation(tx, scope, &id)? {
            result.insert(id, value);
        }
    }
    Ok(result)
}

/// Incremental `CoverageMiss` Work observation: reads `work_item_id` from
/// resident `Message` records when present and reuses existing Work
/// observations from `base`, querying SQLite only for newly referenced IDs.
pub(super) fn load_incremental_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    base: &ResidentInputEvidence,
    mandatory: &BTreeSet<Key>,
    sources: &BTreeSet<String>,
) -> Result<BTreeMap<String, ExecutionWorkObservation>> {
    let base_records = base.records_map();
    let base_work = &base.coverage().execution.work_items;
    let mut ids = mandatory
        .iter()
        .filter(|x| x.family == Family::WorkExecution)
        .map(|x| x.id.clone())
        .collect::<BTreeSet<_>>();
    for id in sources {
        if let Some(record) = base_records.get(&Key::new(Family::Message, id)) {
            if let PreparedInputEvidence::Message(message) = &record.record {
                if let Some(work) = &message.work_item_id {
                    ids.insert(work.clone());
                }
            }
            continue;
        }
        let work: Option<String> = tx
            .query_row(
                "SELECT json_extract(payload_json,'$.work_item_id') FROM messages
             WHERE agent_id=?1 AND identity_incarnation=?2 AND evidence_id=?3
               AND input_evidence_revision IS NOT NULL",
                params![scope.agent_id, scope.identity_incarnation, id],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        if let Some(work) = work {
            ids.insert(work);
        }
    }
    let mut result = BTreeMap::new();
    for id in ids {
        if let Some(existing) = base_work.get(&id) {
            result.insert(id, existing.clone());
        } else if let Some(value) = canonical_observation(tx, scope, &id)? {
            result.insert(id, value);
        }
    }
    Ok(result)
}

pub(super) fn register_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    records: &[CanonicalInputEvidence],
) -> Result<BTreeMap<String, ExecutionWorkObservation>> {
    let mut result = BTreeMap::new();
    for record in records {
        let id = match record {
            CanonicalInputEvidence::WorkExecution { work_item_id, .. } => Some(work_item_id),
            CanonicalInputEvidence::Message(message) => message.work_item_id.as_ref(),
            _ => None,
        };
        if let Some(id) = id {
            if let Some(value) = canonical_observation(tx, scope, id)? {
                result.insert(id.clone(), value);
            }
        }
    }
    Ok(result)
}

pub(super) fn prune_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    keys: &[Key],
) -> Result<BTreeMap<String, ExecutionWorkObservation>> {
    let mut result = BTreeMap::new();
    for key in keys.iter().filter(|x| x.family == Family::WorkExecution) {
        if let Some(revision) = canonical_input::prune_revision_on(tx, scope, key)? {
            result.insert(
                key.id.clone(),
                ExecutionWorkObservation {
                    revision,
                    presence: ExecutionWorkPresence::Pruned,
                },
            );
        }
    }
    Ok(result)
}

#[cfg(holon_lib_test_shard = "b")]
#[cfg(test)]
#[path = "input_evidence_work_observation/tests.rs"]
mod tests;
