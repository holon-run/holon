//! Execution coverage derived from scoped canonical rows.
//! The fixed-seed capture helpers are only used by historical migrations.
use super::*;
use crate::domain::execution_protocol::{ExecutionAttemptState, WorkItemExecutionState};
use crate::runtime::resident_input_evidence::{
    ExecutionInputCoverage, ExecutionInputDelta, ExecutionSourceCoverage, SourceAttemptObservation,
};

const MAX_ID_BYTES: usize = 4096;
const MAX_ORDER_BYTES: usize = 512;

fn allocation_ordinal(source: &str, id: &str) -> Option<u64> {
    let base = format!("activation:message:{source}");
    if id == base {
        return Some(1);
    }
    id.strip_prefix(&format!("{base}:attempt:"))?
        .parse::<u64>()
        .ok()
        .filter(|n| *n >= 2)
}
fn metadata_digest(value: &ExecutionSourceCoverage) -> Result<String> {
    Ok(bytes_digest(serde_json::to_string(value)?.as_bytes()))
}
fn source_raw_metadata(
    tx: &Transaction<'_>,
    agent: &str,
    source: &str,
    _limit: usize,
) -> Result<BTreeMap<String, SourceAttemptObservation>> {
    // Reject oversized scalar metadata before copying it into Rust. No attempt
    // payload, source identity JSON, or body bytes are loaded here.
    let invalid: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM execution_protocol_attempts
        WHERE agent_id=?1 AND json_extract(payload_json,'$.source_message_id')=?2
          AND (length(CAST(attempt_id AS BLOB))>?3
            OR length(CAST(json_extract(payload_json,'$.admitted_at') AS BLOB))>?4
            OR length(CAST(json_extract(payload_json,'$.turn_id') AS BLOB))>?3
            OR length(CAST(terminal_outcome_id AS BLOB))>?3
            OR json_type(payload_json,'$.admitted_at')!='text'))",
        params![agent, source, MAX_ID_BYTES, MAX_ORDER_BYTES],
        |r| r.get(0),
    )?;
    ensure!(
        !invalid,
        "execution source scalar metadata exceeds preparation bounds"
    );
    let mut statement = tx.prepare(
        "SELECT attempt_id,json_extract(payload_json,'$.admitted_at'),lifecycle_state,
          json_extract(payload_json,'$.turn_id'),terminal_outcome_id
        FROM execution_protocol_attempts
        WHERE agent_id=?1 AND json_extract(payload_json,'$.source_message_id')=?2
        ORDER BY json_extract(payload_json,'$.admitted_at'),attempt_id",
    )?;
    let rows = statement.query_map(params![agent, source], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, Option<String>>(3)?,
            r.get::<_, Option<String>>(4)?,
        ))
    })?;
    let mut result = BTreeMap::new();
    for row in rows {
        let (attempt_id, admitted_at, state, turn_id_hint, terminal_outcome_id) = row?;

        let state = match state.as_str() {
            "open" => ExecutionAttemptState::Open,
            "settled" => ExecutionAttemptState::Settled,
            "interrupted" => ExecutionAttemptState::Interrupted,
            "protocol_violation" => ExecutionAttemptState::ProtocolViolation,
            _ => anyhow::bail!("invalid normalized execution attempt lifecycle"),
        };
        result.insert(
            attempt_id.clone(),
            SourceAttemptObservation {
                attempt_id,
                allocation_ordinal: 0,
                admitted_at,
                state,
                turn_id_hint,
                terminal_outcome_id,
                pruned: false,
            },
        );
    }
    Ok(result)
}
fn freeze_ordinals(
    source: &str,
    records: &mut BTreeMap<String, SourceAttemptObservation>,
) -> Result<u64> {
    let mut highwater = records
        .keys()
        .filter_map(|id| allocation_ordinal(source, id))
        .max()
        .unwrap_or(0);
    let mut used = BTreeSet::new();
    for record in records.values_mut() {
        if let Some(ordinal) = allocation_ordinal(source, &record.attempt_id) {
            ensure!(
                used.insert(ordinal),
                "duplicate legacy execution allocation ordinal"
            );
            record.allocation_ordinal = ordinal;
        }
    }
    let mut arbitrary = records
        .values()
        .filter(|x| x.allocation_ordinal == 0)
        .map(|x| (x.admitted_at.clone(), x.attempt_id.clone()))
        .collect::<Vec<_>>();
    arbitrary.sort();
    for (_, id) in arbitrary {
        highwater = highwater
            .checked_add(1)
            .context("execution ordinal overflow")?;
        records
            .get_mut(&id)
            .expect("frozen metadata member")
            .allocation_ordinal = highwater;
    }
    Ok(highwater)
}
fn observe_metadata(
    count: usize,
    bytes: usize,
    record_limit: usize,
    byte_limit: usize,
) -> Result<()> {
    tracing::trace!(
        count,
        bytes,
        record_limit,
        byte_limit,
        "execution metadata observation"
    );
    Ok(())
}
/// Freeze the bodies the ordinary reader requires for mandatory sources,
/// not merely their ordering metadata. Existing fixed sources keep their cut.
pub(super) fn fixed_required_body_keys_tx(
    tx: &Transaction<'_>,
    seed: &str,
    agent: &str,
    mandatory: &BTreeSet<Key>,
) -> Result<BTreeSet<Key>> {
    let mut sources = BTreeMap::new();
    let mut count = 0usize;
    let mut bytes = 0usize;
    for key in mandatory.iter().filter(|key| key.family == Family::Message) {
        let coverage = if let Some(fixed) = fixed_seed_source_on(
            tx,
            Some(seed),
            &key.id,
            MAX_RECORDS.saturating_sub(count),
            MAX_METADATA_BYTES.saturating_sub(bytes),
        )? {
            fixed
        } else {
            let mut attempts =
                source_raw_metadata(tx, agent, &key.id, MAX_RECORDS.saturating_sub(count))?;
            let allocation_highwater = freeze_ordinals(&key.id, &mut attempts)?;
            ExecutionSourceCoverage {
                source_message_id: key.id.clone(),
                revision: 0,
                allocation_highwater,
                attempts,
            }
        };
        count = count.saturating_add(1 + coverage.attempts.len());
        bytes = bytes.saturating_add(coverage.metadata_bytes()?);
        observe_metadata(count, bytes, MAX_RECORDS, MAX_METADATA_BYTES)?;
        sources.insert(key.id.clone(), coverage);
    }
    Ok(ExecutionInputCoverage {
        sources,
        ..Default::default()
    }
    .required_body_keys(mandatory))
}

/// Only a fixed seed actor calls this; a second phase cannot replace a source
/// already frozen in that seed. Metadata grants no Attempt/Outcome body IDs.
pub(super) fn capture_sources_tx(
    tx: &Transaction<'_>,
    seed: &str,
    phase: &str,
    agent: &str,
    mandatory: &BTreeSet<Key>,
    base_count: usize,
    base_bytes: usize,
) -> Result<(String, usize, usize)> {
    let mut sources = BTreeSet::new();
    let mut source_id_bytes = 0usize;
    for key in mandatory {
        match key.family {
            Family::Message => {
                if sources.insert(key.id.clone()) {
                    source_id_bytes = source_id_bytes.saturating_add(key.id.len());
                }
            }
            Family::Attempt => {
                let source:Option<String>=tx.query_row("SELECT json_extract(payload_json,'$.source_message_id') FROM execution_protocol_attempts WHERE agent_id=?1 AND attempt_id=?2",params![agent,key.id],|r|r.get(0)).optional()?.flatten();
                if let Some(source) = source {
                    if sources.insert(source.clone()) {
                        source_id_bytes = source_id_bytes.saturating_add(source.len());
                    }
                }
            }
            _ => {}
        }
        observe_metadata(
            base_count.saturating_add(sources.len()),
            base_bytes.saturating_add(source_id_bytes),
            MAX_RECORDS,
            MAX_METADATA_BYTES,
        )?;
    }
    let (stored_count,stored_bytes):(i64,i64)=tx.query_row("SELECT COALESCE(SUM(1+(SELECT count(*) FROM json_each(s.metadata_json,'$.attempts'))),0),COALESCE(SUM(length(CAST(s.metadata_json AS BLOB))),0) FROM input_evidence_execution_seed_sources s WHERE seed_id=?1",[seed],|r|Ok((r.get(0)?,r.get(1)?)))?;
    let mut count = base_count.saturating_add(usize::try_from(stored_count)?);
    let mut bytes = base_bytes
        .saturating_add(usize::try_from(stored_bytes)?)
        .saturating_add(usize::try_from(stored_count)?.saturating_mul(128));
    observe_metadata(count, bytes, MAX_RECORDS, MAX_METADATA_BYTES)?;
    let mut manifest = Vec::new();
    for source in sources {
        ensure!(
            source.len() <= MAX_ID_BYTES,
            "execution source ID exceeds preparation bounds"
        );
        let existing =
            fixed_seed_source_on(tx, Some(seed), &source, MAX_RECORDS, MAX_METADATA_BYTES)?;
        let already_frozen = existing.is_some();
        let coverage = if let Some(existing) = existing {
            existing
        } else {
            let mut attempts =
                source_raw_metadata(tx, agent, &source, MAX_RECORDS.saturating_sub(count))?;
            let allocation_highwater = freeze_ordinals(&source, &mut attempts)?;
            let coverage = ExecutionSourceCoverage {
                source_message_id: source.clone(),
                revision: 0,
                allocation_highwater,
                attempts,
            };
            coverage.validate()?;
            let json = serde_json::to_string(&coverage)?;
            let digest = metadata_digest(&coverage)?;
            // The caller's transaction also seals its fixed capture checkpoint.
            tx.execute("INSERT INTO input_evidence_execution_seed_sources(seed_id,capture_phase,source_message_id,metadata_json,content_digest) VALUES(?1,?2,?3,?4,?5)",params![seed,phase,source,json,digest])?;
            coverage
        };
        if !already_frozen {
            count = count.saturating_add(1 + coverage.attempts.len());
            bytes = bytes.saturating_add(metadata_bytes(&coverage)?);
        }
        observe_metadata(count, bytes, MAX_RECORDS, MAX_METADATA_BYTES)?;
        manifest.push((source, metadata_digest(&coverage)?));
    }
    Ok((
        bytes_digest(serde_json::to_string(&manifest)?.as_bytes()),
        count,
        bytes,
    ))
}
fn metadata_bytes(source: &ExecutionSourceCoverage) -> Result<usize> {
    source.metadata_bytes()
}
fn decode_source(
    source: &str,
    json: String,
    digest: String,
    revision: u64,
    limit: usize,
    bytes: usize,
) -> Result<ExecutionSourceCoverage> {
    ensure!(
        bytes_digest(json.as_bytes()) == digest,
        "execution source metadata digest mismatch"
    );
    let record: ExecutionSourceCoverage = serde_json::from_str(&json)?;
    ensure!(
        record.source_message_id == source && record.revision == revision,
        "execution source header/payload mismatch"
    );
    record.validate()?;
    observe_metadata(
        1 + record.attempts.len(),
        metadata_bytes(&record)?,
        limit,
        bytes,
    )?;
    Ok(record)
}
fn fixed_seed_source_on(
    tx: &Transaction<'_>,
    seed: Option<&str>,
    source: &str,
    limit: usize,
    bytes: usize,
) -> Result<Option<ExecutionSourceCoverage>> {
    let Some(seed) = seed else { return Ok(None) };
    let header:Option<(i64,i64)>=tx.query_row("SELECT length(CAST(metadata_json AS BLOB)),(SELECT count(*) FROM json_each(metadata_json,'$.attempts')) FROM input_evidence_execution_seed_sources WHERE seed_id=?1 AND source_message_id=?2",params![seed,source],|r|Ok((r.get(0)?,r.get(1)?))).optional()?;
    let Some((size, count)) = header else {
        return Ok(None);
    };
    observe_metadata(
        1 + usize::try_from(count)?,
        usize::try_from(size)?,
        limit,
        bytes,
    )?;

    let (json,digest):(String,String)=tx.query_row("SELECT metadata_json,content_digest FROM input_evidence_execution_seed_sources WHERE seed_id=?1 AND source_message_id=?2",params![seed,source],|r|Ok((r.get(0)?,r.get(1)?)))?;
    decode_source(source, json, digest, 0, limit, bytes).map(Some)
}
fn canonical_source_on(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    source: &str,
) -> Result<Option<ExecutionSourceCoverage>> {
    ensure!(
        source.len() <= MAX_ID_BYTES,
        "execution source ID exceeds metadata bound"
    );
    let key = Key::new(Family::Message, source);
    let revision = canonical_input::revision_on(tx, scope, &key)?;
    let pruned = canonical_input::prune_revision_on(tx, scope, &key)?;
    let Some(mut revision) = pruned.or(revision) else {
        return Ok(None);
    };
    let mut statement = tx.prepare(
        "SELECT attempt_id,json_extract(payload_json,'$.admitted_at'),lifecycle_state,
                json_extract(payload_json,'$.turn_id'),terminal_outcome_id,input_evidence_revision
           FROM execution_protocol_attempts
          WHERE agent_id=?1 AND identity_incarnation=?2 AND input_evidence_revision IS NOT NULL
            AND json_extract(payload_json,'$.source_message_id')=?3
          ORDER BY json_extract(payload_json,'$.admitted_at'),attempt_id",
    )?;
    let mut rows = statement.query(params![scope.agent_id, scope.identity_incarnation, source])?;
    let mut attempts = BTreeMap::new();
    while let Some(row) = rows.next()? {
        let attempt_id: String = row.get(0)?;
        let admitted_at: String = row.get(1)?;
        let turn_id_hint: Option<String> = row.get(3)?;
        let terminal_outcome_id: Option<String> = row.get(4)?;
        ensure!(
            attempt_id.len() <= MAX_ID_BYTES
                && admitted_at.len() <= MAX_ORDER_BYTES
                && turn_id_hint
                    .as_ref()
                    .is_none_or(|id| id.len() <= MAX_ID_BYTES)
                && terminal_outcome_id
                    .as_ref()
                    .is_none_or(|id| id.len() <= MAX_ID_BYTES),
            "execution source scalar metadata exceeds preparation bounds"
        );
        let state = match row.get_ref(2)?.as_str()? {
            "open" => ExecutionAttemptState::Open,
            "settled" => ExecutionAttemptState::Settled,
            "interrupted" => ExecutionAttemptState::Interrupted,
            "protocol_violation" => ExecutionAttemptState::ProtocolViolation,
            _ => anyhow::bail!("invalid normalized execution attempt lifecycle"),
        };
        revision = revision
            .checked_add(row.get(5)?)
            .context("execution source revision overflow")?;
        attempts.insert(
            attempt_id.clone(),
            SourceAttemptObservation {
                attempt_id,
                allocation_ordinal: 0,
                admitted_at,
                state,
                turn_id_hint,
                terminal_outcome_id,
                pruned: false,
            },
        );
    }
    // Native attempt IDs encode their source and allocation ordinal. Recover
    // these reservations from scoped prune markers without retaining payloads.
    let base = format!("activation:message:{source}");
    let lower = format!("{base}:attempt:");
    let upper = format!("{base}:attempt;");
    let mut statement = tx.prepare(
        "SELECT record_id,prune_revision FROM input_evidence_prune_tombstones
          WHERE agent_id=?1 AND identity_incarnation=?2 AND family='attempt'
            AND (record_id=?3 OR (record_id>=?4 AND record_id<?5))",
    )?;
    let mut rows = statement.query(params![
        scope.agent_id,
        scope.identity_incarnation,
        base,
        lower,
        upper
    ])?;
    while let Some(row) = rows.next()? {
        let attempt_id: String = row.get(0)?;
        if allocation_ordinal(source, &attempt_id).is_none() {
            continue;
        }
        ensure!(
            !attempts.contains_key(&attempt_id),
            "pruned Attempt still has a canonical row"
        );
        revision = revision
            .checked_add(row.get(1)?)
            .context("execution source revision overflow")?;
        attempts.insert(
            attempt_id.clone(),
            SourceAttemptObservation {
                attempt_id,
                allocation_ordinal: 0,
                admitted_at: String::new(),
                state: ExecutionAttemptState::Settled,
                turn_id_hint: None,
                terminal_outcome_id: None,
                pruned: true,
            },
        );
    }
    let allocation_highwater = canonical_ordinals(source, &mut attempts)?;
    Ok(Some(ExecutionSourceCoverage {
        source_message_id: source.into(),
        revision,
        allocation_highwater,
        attempts,
    }))
}

fn canonical_ordinals(
    source: &str,
    attempts: &mut BTreeMap<String, SourceAttemptObservation>,
) -> Result<u64> {
    let mut used = BTreeSet::new();
    let mut legacy = Vec::new();
    for observation in attempts.values_mut() {
        if let Some(ordinal) = allocation_ordinal(source, &observation.attempt_id) {
            ensure!(used.insert(ordinal), "duplicate Attempt allocation ordinal");
            observation.allocation_ordinal = ordinal;
        } else {
            legacy.push(observation);
        }
    }
    // Legacy IDs lack an explicit ordinal. Fill gaps in their original order;
    // future native allocations above the highwater cannot shift them.
    legacy.sort_by(|a, b| (&a.admitted_at, &a.attempt_id).cmp(&(&b.admitted_at, &b.attempt_id)));
    let mut next = 1u64;
    for observation in legacy {
        while !used.insert(next) {
            next = next.checked_add(1).context("execution ordinal overflow")?;
        }
        observation.allocation_ordinal = next;
    }
    Ok(used.last().copied().unwrap_or(0))
}

pub(super) fn load_coverage_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    binding: &Binding,
    sources: &BTreeSet<String>,
    limit: usize,
    bytes: usize,
) -> Result<ExecutionInputCoverage> {
    let initialized = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM execution_protocol_partitions WHERE agent_id=?1)",
        [&scope.agent_id],
        |r| r.get(0),
    )?;
    let mut result = ExecutionInputCoverage {
        initialized,
        ..Default::default()
    };
    for source in sources {
        if let Some(record) = canonical_source_on(tx, scope, source)? {
            result.sources.insert(source.clone(), record);
        }
    }
    for key in qualified_live_protocol_keys(tx, scope, binding, limit)? {
        match key.family {
            Family::Attempt => {
                result.open_attempt_ids.insert(key.id);
            }
            Family::WorkExecution => {
                result.nonterminal_work_item_ids.insert(key.id);
            }
            _ => unreachable!(),
        }
    }
    observe_metadata(
        result.metadata_count(),
        result.metadata_bytes()?,
        limit,
        bytes,
    )?;
    ensure!(
        result.open_attempt_ids.len() <= 1,
        "multiple qualified Open attempts"
    );
    Ok(result)
}

/// Incremental `CoverageMiss` extension: reuses `base`'s already-verified
/// `initialized`, `open_attempt_ids`, `nonterminal_work_item_ids`, and
/// previously observed `sources`, querying SQLite only for newly requested
/// `sources` that were absent from `base`.
pub(super) fn load_incremental_coverage_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    base: &ExecutionInputCoverage,
    sources: &BTreeSet<String>,
    limit: usize,
    bytes: usize,
) -> Result<ExecutionInputCoverage> {
    let mut result = ExecutionInputCoverage {
        initialized: base.initialized,
        open_attempt_ids: base.open_attempt_ids.clone(),
        nonterminal_work_item_ids: base.nonterminal_work_item_ids.clone(),
        sources: BTreeMap::new(),
        work_items: BTreeMap::new(),
    };
    for source in sources {
        if let Some(existing) = base.sources.get(source) {
            result.sources.insert(source.clone(), existing.clone());
        } else if let Some(record) = canonical_source_on(tx, scope, source)? {
            result.sources.insert(source.clone(), record);
        }
    }
    observe_metadata(
        result.metadata_count(),
        result.metadata_bytes()?,
        limit,
        bytes,
    )?;
    ensure!(
        result.open_attempt_ids.len() <= 1,
        "multiple qualified Open attempts"
    );
    Ok(result)
}

/// Canonical scope/revision registration must happen for the entire write set
/// before deriving these ephemeral replacements from the same transaction.
pub(super) fn register_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    _binding: &Binding,
    records: &[CanonicalInputEvidence],
) -> Result<ExecutionInputDelta> {
    let mut delta = ExecutionInputDelta {
        work_items: execution_work::register_tx(tx, scope, records)?,
        ..Default::default()
    };
    let mut sources = BTreeSet::new();
    for record in records {
        match record {
            CanonicalInputEvidence::Message(message) => {
                sources.insert(message.id.as_str());
            }
            CanonicalInputEvidence::Attempt(attempt) => {
                delta.initialized = Some(true);
                delta.open_attempts.insert(
                    attempt.attempt_id.clone(),
                    attempt.state == ExecutionAttemptState::Open,
                );
                if let Some(source) = &attempt.source_message_id {
                    sources.insert(source);
                }
            }
            CanonicalInputEvidence::Outcome(_) => delta.initialized = Some(true),
            CanonicalInputEvidence::WorkExecution {
                work_item_id,
                record,
            } => {
                delta.initialized = Some(true);
                delta.nonterminal_work_items.insert(
                    work_item_id.clone(),
                    !matches!(record.state, WorkItemExecutionState::Terminal { .. }),
                );
            }
            _ => {}
        }
    }
    for source in sources {
        if let Some(coverage) = canonical_source_on(tx, scope, source)? {
            delta.sources.insert(source.to_owned(), coverage);
        }
    }
    if delta.initialized == Some(true) {
        let initialized: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM execution_protocol_partitions WHERE agent_id=?1)",
            [&scope.agent_id],
            |r| r.get(0),
        )?;
        ensure!(initialized, "execution record writer omitted its partition");
    }
    Ok(delta)
}

pub(super) fn prune_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    _binding: &Binding,
    keys: &[Key],
) -> Result<ExecutionInputDelta> {
    let mut delta = ExecutionInputDelta {
        work_items: execution_work::prune_tx(tx, scope, keys)?,
        ..Default::default()
    };
    let mut sources = BTreeSet::new();
    for key in keys {
        match key.family {
            Family::Attempt => {
                delta.open_attempts.insert(key.id.clone(), false);
                if let Some(base) = key.id.strip_prefix("activation:message:") {
                    let source = base
                        .rsplit_once(":attempt:")
                        .filter(|(source, _)| allocation_ordinal(source, &key.id).is_some())
                        .map_or(base, |(source, _)| source);
                    sources.insert(source);
                }
            }
            Family::WorkExecution => {
                delta.nonterminal_work_items.insert(key.id.clone(), false);
            }
            Family::Message => {
                sources.insert(&key.id);
            }
            _ => {}
        }
    }
    for source in sources {
        if let Some(coverage) = canonical_source_on(tx, scope, source)? {
            delta.sources.insert(source.to_owned(), coverage);
        }
    }
    Ok(delta)
}

#[cfg(holon_lib_test_shard = "b")]
#[cfg(test)]
#[path = "input_evidence_execution_tests.rs"]
mod tests;
