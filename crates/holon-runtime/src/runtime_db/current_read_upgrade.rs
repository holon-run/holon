//! v129-only adoption from prior Current writes, Episode receipts and the fixed upgrade cut.
use super::*;
use crate::{
    runtime::resident_input_evidence::InputEvidenceScope,
    types::{AuditEvent, MessageEnvelope, QueueEntryRecord, QueueEntryStatus},
};
use holon_domain::{episode_memory::EpisodeMemoryReceipt, EpisodeMemoryInvocation};
use holon_storage::episode_continuity::EPISODE_MEMORY_PHASE;

#[derive(Default)]
struct Counts {
    queue: usize,
    event: usize,
    history_only_event: usize,
    tombstones: usize,
    skipped_records: usize,
    skipped_seeds: usize,
}

/// Conversion and validation of one historical record may fail without blocking
/// its neighbors. Do not treat failures to prepare, step, or write SQL as drift.
fn historical<T>(value: Result<T>, skipped: &mut usize) -> Result<Option<T>> {
    match value {
        Ok(value) => Ok(Some(value)),
        Err(error)
            if error.downcast_ref::<rusqlite::Error>().is_none_or(|error| {
                matches!(
                    error,
                    rusqlite::Error::QueryReturnedNoRows
                        | rusqlite::Error::InvalidColumnType(..)
                        | rusqlite::Error::FromSqlConversionFailure(..)
                        | rusqlite::Error::IntegralValueOutOfRange(..)
                        | rusqlite::Error::Utf8Error(..)
                )
            }) =>
        {
            *skipped += 1;
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

pub(in crate::runtime_db) fn backfill_tx(tx: &Transaction<'_>) -> Result<()> {
    let mut counts = Counts::default();
    backfill_acknowledged(tx, &mut counts)?;
    backfill_episode_event_history(tx, &mut counts)?;
    backfill_fixed_seeds(tx, &mut counts)?;
    if counts.skipped_records > 0 || counts.skipped_seeds > 0 {
        tracing::warn!(
            schema_version = 129,
            skipped_records = counts.skipped_records,
            skipped_seeds = counts.skipped_seeds,
            "skipped missing or invalid historical CurrentRead evidence"
        );
    }
    tracing::info!(
        schema_version = 129,
        queue = counts.queue,
        event = counts.event,
        history_only_event = counts.history_only_event,
        tombstones = counts.tombstones,
        "migrated canonical CurrentRead ownership"
    );
    Ok(())
}

fn backfill_acknowledged(tx: &Transaction<'_>, counts: &mut Counts) -> Result<()> {
    backfill_tombstones(tx, counts)?;

    let mut statement = tx.prepare(
        "SELECT q.agent_id,q.identity_incarnation,q.family,q.record_id,q.revision,q.content_digest,
                r.revision,
                EXISTS(SELECT 1 FROM current_read_qualification other
                       WHERE other.family=q.family AND other.record_id=q.record_id
                         AND other.qualification_state='qualified'
                         AND (other.agent_id<>q.agent_id OR other.identity_incarnation<>q.identity_incarnation)),
                EXISTS(SELECT 1 FROM current_read_prune_tombstones t
                       WHERE t.agent_id=q.agent_id AND t.identity_incarnation=q.identity_incarnation
                         AND t.family=q.family AND t.record_id=q.record_id)
         FROM current_read_qualification q
         LEFT JOIN current_read_revisions r
           ON r.agent_id=q.agent_id AND r.identity_incarnation=q.identity_incarnation
         WHERE q.qualification_state='qualified'",
    )?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        let record = (|| -> Result<_> {
            let agent: &str = row.get_ref(0)?.as_str()?;
            let incarnation: i64 = row.get(1)?;
            let family: &str = row.get_ref(2)?.as_str()?;
            let id: &str = row.get_ref(3)?.as_str()?;
            let revision: i64 = row.get(4)?;
            let digest: &str = row.get_ref(5)?.as_str()?;
            let watermark: i64 = row.get(6)?;
            ensure!(
                !agent.is_empty()
                    && !id.is_empty()
                    && incarnation > 0
                    && revision > 0
                    && revision <= watermark
                    && !row.get::<_, bool>(7)?
                    && !row.get::<_, bool>(8)?,
                "invalid or fenced historical CurrentRead address"
            );
            match family {
                "queue" => {
                    load_queue(tx, agent, id, digest)?;
                }
                "event" => validate_event(tx, agent, id, digest)?,
                _ => anyhow::bail!("unknown historical CurrentRead family"),
            }
            Ok((agent, incarnation, family, id, revision))
        })();
        if let Some((agent, incarnation, family, id, revision)) =
            historical(record, &mut counts.skipped_records)?
        {
            bind(tx, agent, incarnation, family, id, revision, counts)?;
        }
    }
    Ok(())
}

fn backfill_episode_event_history(tx: &Transaction<'_>, counts: &mut Counts) -> Result<()> {
    let mut receipts = tx.prepare(
        "SELECT agent_id,identity_incarnation,turn_id,command_digest,invocation_json,
                finalized_episode_id,result_json,committed_at
         FROM episode_memory_results WHERE phase_version=?1",
    )?;
    let mut event = tx.prepare(
        "SELECT agent_id,event_seq,kind,created_at,data_json FROM audit_events
         WHERE audit_event_id=?1
           AND identity_incarnation IS NULL AND current_read_revision IS NULL
           AND NOT EXISTS(SELECT 1 FROM current_read_qualification q
                          WHERE q.family='event' AND q.record_id=?1
                            AND q.qualification_state<>'unborn')
           AND NOT EXISTS(SELECT 1 FROM current_read_prune_tombstones p
                          WHERE p.family='event' AND p.record_id=?1)",
    )?;
    // A receipt can bind an idempotent append that found a preexisting row.
    // Conflicting generations are therefore ambiguous, not first-writer wins.
    let mut bindings = std::collections::BTreeMap::new();
    let mut rows = receipts.query([EPISODE_MEMORY_PHASE])?;
    while let Some(row) = rows.next()? {
        let Some(receipt) = historical(decode_episode_receipt(row), &mut counts.skipped_records)?
        else {
            continue;
        };
        let agent = &receipt.key.agent_id;
        let incarnation = i64::try_from(receipt.key.identity_incarnation)?;
        for binding in receipt.audit_bindings {
            let id = &binding.audit_event_id;
            let exact = (|| -> Result<bool> {
                ensure!(
                    !id.is_empty() && !binding.event_log_epoch.is_empty(),
                    "empty Episode Event binding"
                );
                let mut rows = event.query([id])?;
                let Some(row) = rows.next()? else {
                    // Already qualified, fenced, or no longer present.
                    return Ok(false);
                };
                let event = validate_event_columns(row, agent, id, row.get_ref(4)?.as_str()?)?;
                ensure!(
                    event.event_seq == binding.event_seq
                        && event.event_log_epoch == binding.event_log_epoch,
                    "historical Episode Event sequence or epoch differs"
                );
                Ok(true)
            })();
            if historical(exact, &mut counts.skipped_records)? != Some(true) {
                continue;
            }
            bindings
                .entry(binding.audit_event_id)
                .and_modify(|owner| {
                    if *owner != Some(incarnation) {
                        *owner = None;
                    }
                })
                .or_insert(Some(incarnation));
        }
    }

    let mut update = tx.prepare(
        "UPDATE audit_events SET identity_incarnation=?2
         WHERE audit_event_id=?1 AND identity_incarnation IS NULL AND current_read_revision IS NULL",
    )?;
    for (id, incarnation) in bindings {
        let Some(incarnation) = incarnation else {
            counts.skipped_records += 1;
            continue;
        };
        ensure!(
            update.execute(params![id, incarnation])? == 1,
            "Event ownership changed during upgrade"
        );
        counts.history_only_event += 1;
    }
    Ok(())
}

fn decode_episode_receipt(row: &rusqlite::Row<'_>) -> Result<EpisodeMemoryReceipt> {
    let receipt: EpisodeMemoryReceipt = serde_json::from_str(row.get_ref(6)?.as_str()?)?;
    let key = &receipt.key;
    ensure!(
        !key.agent_id.is_empty()
            && key.agent_id == row.get_ref(0)?.as_str()?
            && key.identity_incarnation > 0
            && key.identity_incarnation == row.get::<_, u64>(1)?
            && !key.actual_dispatch_turn_id.is_empty()
            && key.actual_dispatch_turn_id == row.get_ref(2)?.as_str()?
            && receipt.phase == EPISODE_MEMORY_PHASE
            && !receipt.command_digest.is_empty()
            && receipt.command_digest == row.get_ref(3)?.as_str()?
            && !receipt.invocation.message_id.trim().is_empty()
            && receipt.invocation.turn_index > 0
            && receipt.invocation
                == serde_json::from_str::<EpisodeMemoryInvocation>(row.get_ref(4)?.as_str()?)?
            && receipt.outcome.finalized_episode_id == row.get::<_, Option<String>>(5)?
            && receipt.committed_at.to_rfc3339() == row.get_ref(7)?.as_str()?,
        "historical Episode receipt columns differ"
    );
    Ok(receipt)
}

fn backfill_tombstones(tx: &Transaction<'_>, counts: &mut Counts) -> Result<()> {
    // Copy explicit fences (and a qualified address whose body is now absent)
    // before considering any positive evidence. An unborn address is not a prune.
    let mut statement = tx.prepare(
        "SELECT q.agent_id,q.identity_incarnation,q.family,q.record_id,q.revision
         FROM current_read_qualification q
         WHERE q.qualification_state IN ('absent','unprepared','pruned')
            OR (q.qualification_state='qualified' AND CASE q.family
                  WHEN 'queue' THEN NOT EXISTS(SELECT 1 FROM queue_entries WHERE message_id=q.record_id)
                  WHEN 'event' THEN NOT EXISTS(SELECT 1 FROM audit_events WHERE audit_event_id=q.record_id)
                END)",
    )?;
    let mut insert = tx.prepare(
        "INSERT INTO current_read_prune_tombstones
           (agent_id,identity_incarnation,family,record_id,prune_revision)
         VALUES (?1,?2,?3,?4,?5)",
    )?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        let address = (|| -> Result<_> {
            let agent = row.get_ref(0)?.as_str()?;
            let incarnation: i64 = row.get(1)?;
            let family = row.get_ref(2)?.as_str()?;
            let id = row.get_ref(3)?.as_str()?;
            let revision: i64 = row.get(4)?;
            ensure!(
                !agent.is_empty()
                    && !id.is_empty()
                    && incarnation > 0
                    && revision > 0
                    && matches!(family, "queue" | "event"),
                "invalid historical CurrentRead fence"
            );
            Ok((agent, incarnation, family, id, revision))
        })();
        if let Some((agent, incarnation, family, id, revision)) =
            historical(address, &mut counts.skipped_records)?
        {
            counts.tombstones +=
                insert.execute(params![agent, incarnation, family, id, revision])?;
        }
    }
    Ok(())
}

fn bind(
    tx: &Transaction<'_>,
    agent: &str,
    incarnation: i64,
    family: &str,
    id: &str,
    revision: i64,
    counts: &mut Counts,
) -> Result<()> {
    let (sql, count) = match family {
        "queue" => (
            "UPDATE queue_entries SET identity_incarnation=?3,current_read_revision=?4
             WHERE message_id=?1 AND agent_id=?2 AND identity_incarnation IS NULL",
            &mut counts.queue,
        ),
        "event" => (
            "UPDATE audit_events SET identity_incarnation=?3,current_read_revision=?4
             WHERE audit_event_id=?1 AND agent_id=?2 AND identity_incarnation IS NULL",
            &mut counts.event,
        ),
        _ => unreachable!("only validated CurrentRead families are bound"),
    };
    ensure!(
        tx.prepare_cached(sql)?
            .execute(params![id, agent, incarnation, revision])?
            == 1,
        "canonical CurrentRead ownership changed during upgrade"
    );
    *count += 1;
    Ok(())
}

fn load_queue(
    tx: &Transaction<'_>,
    agent: &str,
    id: &str,
    digest: &str,
) -> Result<QueueEntryRecord> {
    let mut statement = tx.prepare_cached(
        "SELECT agent_id,priority,status,created_at,updated_at,payload_json
         FROM queue_entries WHERE message_id=?1",
    )?;
    let mut rows = statement.query([id])?;
    let row = rows
        .next()?
        .context("historical CurrentRead Queue is absent")?;
    let payload = row.get_ref(5)?.as_str()?;
    ensure!(
        bytes_digest(payload.as_bytes()) == digest,
        "historical Queue digest differs"
    );
    let queue: QueueEntryRecord = serde_json::from_str(payload)?;
    ensure!(
        queue.message_id == id
            && queue.agent_id == agent
            && row.get_ref(0)?.as_str()? == agent
            && serde_json::to_value(&queue.priority)?.as_str() == Some(row.get_ref(1)?.as_str()?)
            && serde_json::to_value(&queue.status)?.as_str() == Some(row.get_ref(2)?.as_str()?)
            && crate::runtime_db::repositories::timestamp(queue.created_at)
                == row.get_ref(3)?.as_str()?
            && crate::runtime_db::repositories::timestamp(queue.updated_at)
                == row.get_ref(4)?.as_str()?,
        "historical Queue columns differ"
    );
    Ok(queue)
}

fn validate_event(tx: &Transaction<'_>, agent: &str, id: &str, digest: &str) -> Result<()> {
    let mut statement = tx.prepare_cached(
        "SELECT agent_id,event_seq,kind,created_at,data_json FROM audit_events WHERE audit_event_id=?1",
    )?;
    let mut rows = statement.query([id])?;
    let row = rows
        .next()?
        .context("historical CurrentRead Event is absent")?;
    let payload = row.get_ref(4)?.as_str()?;
    ensure!(
        bytes_digest(payload.as_bytes()) == digest,
        "historical Event digest differs"
    );
    validate_event_columns(row, agent, id, payload)?;
    Ok(())
}

fn validate_event_columns(
    row: &rusqlite::Row<'_>,
    agent: &str,
    id: &str,
    payload: &str,
) -> Result<AuditEvent> {
    let event: AuditEvent = serde_json::from_str(payload)?;
    ensure!(
        event.id == id
            && row.get_ref(0)?.as_str()? == agent
            && event.event_seq > 0
            && event.event_seq == row.get::<_, u64>(1)?
            && event.kind == row.get_ref(2)?.as_str()?
            && crate::runtime_db::repositories::timestamp(event.created_at)
                == row.get_ref(3)?.as_str()?,
        "historical Event columns differ"
    );
    Ok(event)
}

fn backfill_fixed_seeds(tx: &Transaction<'_>, counts: &mut Counts) -> Result<()> {
    // Name-accepted fixture lineages can reach v129 with the identity registry
    // recorded but never materialized; without registry identities no fixed
    // seed can be validated, so the seed cut stays empty.
    let registry: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='agent_identities')",
        [],
        |row| row.get(0),
    )?;
    if !registry {
        return Ok(());
    }
    let boundary: Option<String> = historical(
        tx.query_row(
            "SELECT value FROM runtime_metadata WHERE key=?1",
            [UPGRADE_BOUNDARY_KEY],
            |row| row.get(0),
        )
        .optional()
        .map_err(Into::into),
        &mut counts.skipped_seeds,
    )?
    .flatten();
    let mut statement = tx.prepare(
        "SELECT c.agent_id,c.identity_incarnation,c.seed_id,s.agent_id,
                s.identity_incarnation,s.boundary_id,s.identity_digest,s.roots_json,
                i.payload_json,s.import_required
         FROM agent_episode_continuity c
         JOIN episode_continuity_seeds s ON s.seed_id=c.seed_id
         JOIN agent_identities i ON i.agent_id=c.agent_id
         WHERE c.mode='legacy_adopted' AND c.policy_version=1
           AND s.source_kind='upgrade_identity' AND i.status='active'",
    )?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        let seed = (|| -> Result<_> {
            let scope = InputEvidenceScope {
                agent_id: row.get(0)?,
                identity_incarnation: row.get(1)?,
            };
            let seed = row.get_ref(2)?.as_str()?;
            ensure!(
                scope.identity_incarnation > 0
                    && row.get_ref(3)?.as_str()? == scope.agent_id
                    && row.get::<_, Option<u64>>(4)? == Some(scope.identity_incarnation)
                    && Some(row.get_ref(5)?.as_str()?) == boundary.as_deref()
                    && !row.get::<_, bool>(9)?,
                "historical CurrentRead seed scope differs"
            );
            let identity: AgentIdentityRecord = serde_json::from_str(row.get_ref(8)?.as_str()?)?;
            ensure!(
                identity.agent_id == scope.agent_id
                    && identity.incarnation == scope.identity_incarnation
                    && identity.status == AgentRegistryStatus::Active
                    && std::str::from_utf8(&seed_identity_digest(&identity)?.0)?
                        == row.get_ref(6)?.as_str()?,
                "historical CurrentRead seed identity differs"
            );
            let roots: EpisodeContinuityRoots = serde_json::from_str(row.get_ref(7)?.as_str()?)?;
            Ok((scope, seed, roots))
        })();
        let Some((scope, seed, roots)) = historical(seed, &mut counts.skipped_seeds)? else {
            continue;
        };
        for (key, frozen) in &roots.record_digests {
            let Some(id) = key.strip_prefix("queue:") else {
                continue;
            };
            // Old observations, positive or negative, take precedence over a seed.
            if tx.prepare_cached(
                "SELECT EXISTS(SELECT 1 FROM current_read_qualification WHERE family='queue' AND record_id=?1)",
            )?.query_row([id], |row| row.get::<_, bool>(0))? {
                continue;
            }
            if historical(
                validate_fixed_queue(tx, &scope, seed, &roots, id, frozen),
                &mut counts.skipped_records,
            )? == Some(true)
            {
                bind(
                    tx,
                    &scope.agent_id,
                    i64::try_from(scope.identity_incarnation)?,
                    "queue",
                    id,
                    1,
                    counts,
                )?;
            }
        }
    }
    Ok(())
}

fn validate_fixed_queue(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    seed: &str,
    roots: &EpisodeContinuityRoots,
    id: &str,
    frozen: &str,
) -> Result<bool> {
    ensure!(
        !id.is_empty(),
        "historical CurrentRead Queue address is empty"
    );
    let queue = load_queue(tx, &scope.agent_id, id, frozen)?;
    if !matches!(
        queue.status,
        QueueEntryStatus::Queued | QueueEntryStatus::Interrupted
    ) {
        return Ok(false);
    }
    let mut statement = tx.prepare_cached(
        "SELECT message_id,payload_json FROM messages WHERE agent_id=?1 AND evidence_id=?2",
    )?;
    let mut rows = statement.query(params![scope.agent_id, id])?;
    let row = rows
        .next()?
        .context("historical CurrentRead Message is absent")?;
    let payload = row.get_ref(1)?.as_str()?;
    ensure!(
        roots
            .record_digests
            .get(&format!("message:{id}"))
            .is_some_and(|digest| *digest == bytes_digest(payload.as_bytes())),
        "historical CurrentRead Message digest differs"
    );
    let message: MessageEnvelope = serde_json::from_str(payload)?;
    ensure!(
        message.id == id
            && message.agent_id == scope.agent_id
            && row.get_ref(0)?.as_str()? == id
            && queue.priority == message.priority
            && queue.created_at == message.created_at,
        "historical CurrentRead Message/Queue address differs"
    );
    crate::runtime_db::input_evidence_snapshot::validate_fixed_upgrade_message_tx(
        tx, scope, seed, id,
    )?;
    Ok(true)
}

#[cfg(holon_lib_test_shard = "b")]
#[cfg(test)]
#[path = "current_read_upgrade_tests.rs"]
mod tests;
