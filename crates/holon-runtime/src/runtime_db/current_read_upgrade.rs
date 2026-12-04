//! v129-only adoption from acknowledged Current writes and the fixed upgrade cut.
use super::*;
use crate::{
    runtime::resident_input_evidence::InputEvidenceScope,
    types::{AuditEvent, MessageEnvelope, QueueEntryRecord, QueueEntryStatus},
};

#[derive(Default)]
struct Counts {
    queue: usize,
    event: usize,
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
    Ok(())
}

fn backfill_fixed_seeds(tx: &Transaction<'_>, counts: &mut Counts) -> Result<()> {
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
