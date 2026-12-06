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
mod tests {
    use super::*;
    #[test]
    fn canonical_work_presence_distinguishes_absence_unowned_and_pruned() -> Result<()> {
        let mut db = rusqlite::Connection::open_in_memory()?;
        let tx = db.transaction()?;
        tx.execute_batch("CREATE TABLE execution_protocol_work_items(agent_id TEXT,work_item_id TEXT,identity_incarnation INTEGER,input_evidence_revision INTEGER);
                          CREATE TABLE input_evidence_prune_tombstones(agent_id TEXT,identity_incarnation INTEGER,family TEXT,record_id TEXT,prune_revision INTEGER);")?;
        let scope = InputEvidenceScope {
            agent_id: "agent".into(),
            identity_incarnation: 1,
        };
        let other_scope = InputEvidenceScope {
            identity_incarnation: 2,
            ..scope.clone()
        };
        let key = Key::new(Family::WorkExecution, "work");
        let roots = BTreeSet::from([key.clone()]);
        let binding = Binding { seed_id: None };
        let absent = load_tx(&tx, &scope, &binding, &roots, &BTreeSet::new())?;
        assert_eq!(absent["work"].presence, ExecutionWorkPresence::Absent);
        tx.execute(
            "INSERT INTO execution_protocol_work_items VALUES('agent','work',NULL,NULL)",
            [],
        )?;
        assert!(canonical_observation(&tx, &scope, "work")?.is_none());
        canonical_input::write_tx(&tx, &scope, &key)?;
        assert_eq!(
            canonical_observation(&tx, &scope, "work")?
                .unwrap()
                .presence,
            ExecutionWorkPresence::Present
        );
        assert!(canonical_observation(&tx, &other_scope, "work")?.is_none());
        tx.execute_batch(
            "DELETE FROM execution_protocol_work_items;
                          INSERT INTO input_evidence_prune_tombstones
                            (agent_id,identity_incarnation,family,record_id,prune_revision)
                          VALUES('agent',1,'work_execution','work',2);",
        )?;
        let delta = prune_tx(&tx, &scope, &[key])?;
        assert_eq!(delta["work"].presence, ExecutionWorkPresence::Pruned);
        assert_eq!(delta["work"].revision, 2);
        assert_eq!(
            canonical_observation(&tx, &other_scope, "work")?
                .unwrap()
                .presence,
            ExecutionWorkPresence::Absent
        );
        Ok(())
    }
}
