//! v131-only handoff. The online Task domain must not use these proofs.
use std::collections::{BTreeMap, BTreeSet};

use anyhow::{ensure, Context, Result};
use holon_domain::input_mutation_receipt::canonical_command_digest;
use holon_domain::task_result_settlement::TaskResultSettlementRecord;
use holon_storage::episode_continuity::{bytes_digest, UPGRADE_BOUNDARY_KEY};
use holon_storage::sequences::observe_runtime_sequence_tx;
use rusqlite::{params, OptionalExtension, Row, Transaction};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::types::{AgentIdentityRecord, AgentRegistryStatus, TaskStatus};

const AUDIT_KEY: &str = "canonical_task_ownership";
const FAMILIES: [Family; 2] = [Family::Task, Family::Result];

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Family {
    Task,
    Result,
}

impl Family {
    fn parse(value: &str) -> Result<Self> {
        match value {
            "task" => Ok(Self::Task),
            "result_settlement" => Ok(Self::Result),
            _ => anyhow::bail!("unknown historical Task family"),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Task => "task",
            Self::Result => "result_settlement",
        }
    }

    fn canonical(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::Task => ("tasks", "task_id", "owner_agent_id"),
            Self::Result => ("task_result_settlements", "result_identity", "agent_id"),
        }
    }

    fn historical_projection(self, tx: &Transaction<'_>) -> Result<&'static str> {
        // Match the exact projection bytes sealed in old proofs. Some legacy
        // lineages reach v131 before the CommandCreation column is installed.
        Ok(match self {
            Self::Task => "json_array(task_id,owner_agent_id,parent_agent_id,child_agent_id,kind,status,summary,input_target,wait_policy,output_path,result_summary,exit_status,terminal_reentry,revision,created_at,updated_at,completed_at,last_message_id,last_turn_id,causation_id,correlation_id)",
            Self::Result if !super::command_task_creation::has_result_source_column(tx)? => {
                "json_array(result_identity,agent_id,task_id,message_id,work_item_id,rejoin_generation,parent_turn_id,state,activation_id,disposition,created_at,updated_at,admitted_at,settled_at,deferred_reason,deferred_at,next_recheck_at)"
            }
            Self::Result => "CASE WHEN command_creation_id IS NULL THEN json_array(result_identity,agent_id,task_id,message_id,work_item_id,rejoin_generation,parent_turn_id,state,activation_id,disposition,created_at,updated_at,admitted_at,settled_at,deferred_reason,deferred_at,next_recheck_at) ELSE json_array(result_identity,agent_id,task_id,message_id,work_item_id,rejoin_generation,parent_turn_id,state,activation_id,disposition,created_at,updated_at,admitted_at,settled_at,deferred_reason,deferred_at,next_recheck_at,command_creation_id) END",
        })
    }
}

#[derive(Default, Serialize)]
struct Counts {
    tombstones: usize,
    incomplete_task_relation_prunes: usize,
    permanent_message_prunes: usize,
    fixed_message_prunes: usize,
    incomplete_message_prunes: usize,
    unbound_fixed_message_prunes: usize,
    transcript_prune_relations: usize,
    incomplete_transcript_prune_relations: usize,
    source_gap_tombstones: usize,
    skipped_source_gap_scopes: usize,
    current: usize,
    fixed: usize,
    blocked: usize,
    preserved_births: usize,
    skipped_births: usize,
    skipped_birth_cursors: usize,
    skipped_records: usize,
    skipped_seeds: usize,
}

/// Caller passes proof validation only, not the writes. Real SQLite errors
/// (including missing tables and all SQLite failure codes) still abort v131.
fn historical<T>(result: Result<T>, skipped: &mut usize) -> Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error)
            if error.downcast_ref::<rusqlite::Error>().is_none_or(|error| {
                matches!(
                    error,
                    rusqlite::Error::FromSqlConversionFailure(..)
                        | rusqlite::Error::IntegralValueOutOfRange(..)
                        | rusqlite::Error::InvalidColumnType(..)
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

pub(super) fn backfill_tx(tx: &Transaction<'_>) -> Result<()> {
    let mut counts = Counts::default();
    backfill_tombstones(tx, &mut counts)?;
    backfill_message_prunes(tx, &mut counts)?;
    let has_scoped_transcript_relations: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master
          WHERE type='table' AND name='task_output_current_input_relations')",
        [],
        |r| r.get(0),
    )?;
    if has_scoped_transcript_relations {
        counts.transcript_prune_relations = backfill_scoped_transcript_prunes(tx)?;
    }
    backfill_bound_scopes(tx, &mut counts, has_scoped_transcript_relations)?;
    counts.incomplete_transcript_prune_relations = tx.query_row(
        "SELECT count(*) FROM input_evidence_prune_tombstones
         WHERE family='transcript' AND related_turn_id IS NULL",
        [],
        |r| r.get(0),
    )?;
    backfill_birth_cursors(tx, &mut counts)?;
    backfill_births(tx, &mut counts)?;
    let now = chrono::Utc::now().to_rfc3339();
    tx.execute(
        "INSERT INTO runtime_metadata (key,value,created_at,updated_at) VALUES (?1,?2,?3,?3)
         ON CONFLICT(key) DO UPDATE SET value=excluded.value,updated_at=excluded.updated_at",
        params![AUDIT_KEY, serde_json::to_string(&counts)?, now],
    )?;
    if counts.skipped_records
        + counts.skipped_seeds
        + counts.skipped_births
        + counts.skipped_birth_cursors
        > 0
    {
        tracing::warn!(
            schema_version = 131,
            skipped_records = counts.skipped_records,
            skipped_seeds = counts.skipped_seeds,
            skipped_births = counts.skipped_births,
            skipped_birth_cursors = counts.skipped_birth_cursors,
            "skipped missing or invalid historical Task ownership or birth records"
        );
    }
    if counts.incomplete_message_prunes + counts.unbound_fixed_message_prunes > 0 {
        tracing::warn!(
            schema_version = 131,
            incomplete_message_prunes = counts.incomplete_message_prunes,
            unbound_fixed_message_prunes = counts.unbound_fixed_message_prunes,
            "missing historical Task Output message prune evidence"
        );
    }
    if counts.incomplete_transcript_prune_relations > 0 {
        tracing::warn!(
            schema_version = 131,
            incomplete_transcript_prune_relations = counts.incomplete_transcript_prune_relations,
            "historical Transcript prunes without a verified parent Turn"
        );
    }
    if counts.skipped_source_gap_scopes > 0 {
        tracing::warn!(
            schema_version = 131,
            skipped_source_gap_scopes = counts.skipped_source_gap_scopes,
            "skipped unverifiable historical Task Output source-gap scopes"
        );
    }
    if counts.incomplete_task_relation_prunes > 0 {
        tracing::warn!(
            schema_version = 131,
            incomplete_task_relation_prunes = counts.incomplete_task_relation_prunes,
            "missing or invalid historical Task prune relation evidence"
        );
    }
    Ok(())
}

fn backfill_scoped_transcript_prunes(tx: &Transaction<'_>) -> Result<usize> {
    // Only the relation from the last canonical revision can describe the
    // physically removed row. A privacy-erased Turn must never be relinked.
    Ok(tx.execute(
        "UPDATE input_evidence_prune_tombstones AS p SET related_turn_id=r.related_turn_id
         FROM task_output_current_input_relations AS r
         WHERE p.family='transcript' AND p.related_turn_id IS NULL
           AND r.agent_id=p.agent_id AND r.identity_incarnation=p.identity_incarnation
           AND r.family=p.family AND r.record_id=p.record_id
           AND r.revision=p.prune_revision-1
           AND typeof(r.related_turn_id)='text' AND r.related_turn_id<>''
           AND NOT EXISTS(SELECT 1 FROM turn_records t
             WHERE t.agent_id=p.agent_id AND t.turn_id=r.related_turn_id
               AND t.content_deleted_at IS NOT NULL)",
        [],
    )?)
}

fn backfill_fixed_transcript_prunes(
    tx: &Transaction<'_>,
    scope: &Scope,
    inventory: &Inventory,
    has_scoped_transcript_relations: bool,
) -> Result<usize> {
    // The inventory has been validated against the bound seed. Its members
    // describe the original cut, never a later canonical revision.
    // Even an uncertain scoped relation rules out falling back to that cut.
    let no_scoped_relation = if has_scoped_transcript_relations {
        "AND NOT EXISTS(SELECT 1 FROM task_output_current_input_relations r
           WHERE r.agent_id=p.agent_id AND r.identity_incarnation=p.identity_incarnation
             AND r.family=p.family AND r.record_id=p.record_id)"
    } else {
        ""
    };
    Ok(tx.execute(
        &format!(
            "UPDATE input_evidence_prune_tombstones AS p SET related_turn_id=f.related_turn_id
             FROM task_query_fixed_input_members AS f
             JOIN task_output_fixed_input_prunes AS old
               ON old.inventory_id=f.inventory_id AND old.family=f.family AND old.record_id=f.record_id
               AND old.fingerprint_json=f.fingerprint_json AND old.content_digest IS NULL
             WHERE p.agent_id=?1 AND p.identity_incarnation=?2 AND f.inventory_id=?3
               AND p.family='transcript' AND p.family=f.family AND p.record_id=f.record_id
               AND p.prune_revision=2 AND p.related_turn_id IS NULL
               AND typeof(f.related_turn_id)='text' AND f.related_turn_id<>''
               AND CASE WHEN json_valid(f.fingerprint_json) THEN
                   json_extract(f.fingerprint_json,'$.related_turn_id')=f.related_turn_id
                   END
               AND NOT EXISTS(SELECT 1 FROM turn_records t
                 WHERE t.agent_id=p.agent_id AND t.turn_id=f.related_turn_id
                   AND t.content_deleted_at IS NOT NULL)
               {no_scoped_relation}"
        ),
        params![scope.agent, scope.incarnation, inventory.id],
    )?)
}

fn backfill_message_prunes(tx: &Transaction<'_>, counts: &mut Counts) -> Result<()> {
    // Keep an incomplete row if the address is known. In particular, a Task
    // source without a header must not look like a known-older source.
    counts.permanent_message_prunes = tx.execute(
        "INSERT INTO task_output_message_prune_tombstones (
            agent_id,identity_incarnation,record_id,prune_revision,
            message_id,message_seq,created_at,task_id,is_result,message_status)
         SELECT p.agent_id,p.identity_incarnation,p.record_id,p.prune_revision,
                CASE WHEN typeof(h.message_id)='text' THEN h.message_id END,
                CASE WHEN typeof(h.message_seq)='integer' THEN h.message_seq END,
                CASE WHEN typeof(h.created_at)='text' AND h.created_at<>''
                      AND typeof(h.message_id) IN ('null','text')
                      AND typeof(h.message_seq) IN ('null','integer') THEN h.created_at END,
                s.task_id,s.is_result,s.message_status
         FROM input_evidence_prune_tombstones p
         LEFT JOIN task_message_order_headers h ON h.agent_id=p.agent_id
           AND h.identity_incarnation=p.identity_incarnation AND h.evidence_id=p.record_id
         LEFT JOIN task_message_sources s ON s.agent_id=p.agent_id
           AND s.identity_incarnation=p.identity_incarnation AND s.source_id=p.record_id
         WHERE p.family='message'",
        [],
    )?;

    // Fixed Task locators used the same revision 1 as fixed InputEvidence.
    // The address comes from the source inventory, not merely the agent on
    // the manifest. The immutable member supplies the original, not latest,
    // order and task role. A matching original locator can still identify a
    // Task when its fixed member is missing, but cannot supply the ordering.
    const FIXED_SOURCE: &str = "
         FROM task_output_fixed_input_prunes p
         LEFT JOIN task_query_fixed_manifests m
           ON m.inventory_id=p.inventory_id AND m.sealed=1
         LEFT JOIN task_message_source_inventory i ON i.query_inventory_id=m.inventory_id
           AND i.agent_id=m.agent_id AND i.origin='fixed'
           AND typeof(i.identity_incarnation)='integer' AND i.identity_incarnation>0";
    counts.fixed_message_prunes = tx.execute(
        &format!(
            "INSERT INTO task_output_message_prune_tombstones (
                agent_id,identity_incarnation,record_id,prune_revision,
                message_id,message_seq,created_at,task_id,is_result,message_status)
             SELECT i.agent_id,i.identity_incarnation,p.record_id,1,
                    CASE WHEN typeof(f.message_id)='text' THEN f.message_id END,
                    CASE WHEN typeof(f.message_seq)='integer' THEN f.message_seq END,
                    CASE WHEN typeof(f.created_at)='text' AND f.created_at<>''
                          AND typeof(f.message_id) IN ('null','text')
                          AND typeof(f.message_seq) IN ('null','integer') THEN f.created_at END,
                    CASE WHEN f.evidence_id IS NOT NULL THEN f.source_task_id ELSE s.task_id END,
                    CASE WHEN f.evidence_id IS NOT NULL THEN f.is_result ELSE s.is_result END,
                    CASE WHEN f.evidence_id IS NOT NULL THEN f.message_status ELSE s.message_status END
             {FIXED_SOURCE}
             LEFT JOIN task_query_fixed_messages f ON f.inventory_id=p.inventory_id
               AND f.evidence_id=p.record_id AND f.content_digest=p.content_digest
             LEFT JOIN task_message_sources s ON f.evidence_id IS NULL AND s.agent_id=i.agent_id
               AND s.identity_incarnation=i.identity_incarnation AND s.source_id=p.record_id
               AND CASE WHEN json_valid(s.source_locator_json) THEN
                   json_extract(s.source_locator_json,'$.revision')=1
                   AND json_extract(s.source_locator_json,'$.content_digest')=p.content_digest
                   END
             WHERE p.family='message' AND i.agent_id IS NOT NULL
             ON CONFLICT(agent_id,identity_incarnation,record_id) DO NOTHING"
        ),
        [],
    )?;
    // The permanent row was inserted first and wins even if incomplete.
    counts.incomplete_message_prunes = tx.query_row(
        "SELECT COUNT(*) FROM task_output_message_prune_tombstones WHERE created_at IS NULL",
        [],
        |r| r.get(0),
    )?;
    counts.unbound_fixed_message_prunes = tx.query_row(
        &format!("SELECT COUNT(*) {FIXED_SOURCE} WHERE p.family='message' AND i.agent_id IS NULL"),
        [],
        |r| r.get(0),
    )?;
    Ok(())
}

fn backfill_birth_cursors(tx: &Transaction<'_>, counts: &mut Counts) -> Result<()> {
    let mut query = tx
        .prepare("SELECT agent_id,identity_incarnation,high_water FROM task_query_birth_cursors")?;
    let mut rows = query.query([])?;
    while let Some(row) = rows.next()? {
        let address = (|| -> Result<_> {
            let agent: String = row.get(0)?;
            let incarnation: i64 = row.get(1)?;
            let high_water = u64::try_from(row.get::<_, i64>(2)?)?;
            ensure!(!agent.is_empty() && incarnation > 0);
            Ok((agent, incarnation, high_water))
        })();
        if let Some((agent, incarnation, high_water)) =
            historical(address, &mut counts.skipped_birth_cursors)?
        {
            // The cursor is an allocation floor, even if its Tasks are gone.
            observe_runtime_sequence_tx(
                tx,
                "task_birth",
                &format!("{incarnation}:{agent}"),
                high_water,
            )?;
        }
    }
    Ok(())
}

fn backfill_births(tx: &Transaction<'_>, counts: &mut Counts) -> Result<()> {
    // Birth rows are not ownership proofs. Match only Tasks already bound to
    // the same agent and incarnation, and reject values beyond the old floor.
    let mut query = tx.prepare(
        "SELECT b.agent_id,b.identity_incarnation,b.task_id,b.birth_seq,c.high_water
         FROM task_query_task_births b
         LEFT JOIN task_query_birth_cursors c
           ON c.agent_id=b.agent_id AND c.identity_incarnation=b.identity_incarnation",
    )?;
    let mut update = tx.prepare(
        "UPDATE tasks SET task_birth_seq=?4
         WHERE task_id=?3 AND owner_agent_id=?1 AND identity_incarnation=?2",
    )?;
    let mut rows = query.query([])?;
    while let Some(row) = rows.next()? {
        let birth = (|| -> Result<_> {
            let seq: i64 = row.get(3)?;
            if seq == 0 {
                return Ok(None); // Fixed/import membership is not a birth.
            }
            let agent: String = row.get(0)?;
            let incarnation: i64 = row.get(1)?;
            let id: String = row.get(2)?;
            let high_water: Option<i64> = row.get(4)?;
            ensure!(!agent.is_empty() && !id.is_empty() && incarnation > 0);
            ensure!(seq > 0 && high_water.is_some_and(|floor| seq <= floor));
            Ok(Some((agent, incarnation, id, seq)))
        })();
        if let Some((agent, incarnation, id, seq)) =
            historical(birth, &mut counts.skipped_births)?.flatten()
        {
            counts.preserved_births += update.execute(params![agent, incarnation, id, seq])?;
        }
    }
    Ok(())
}

fn backfill_tombstones(tx: &Transaction<'_>, counts: &mut Counts) -> Result<()> {
    // This historical selector source is optional; the prune itself is not.
    let has_members: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='task_query_task_members')",
        [],
        |r| r.get(0),
    )?;
    let mut members = has_members
        .then(|| {
            tx.prepare(
                "SELECT reply_message_id,parent_turn_id,task_status,content_digest,projection_digest,header_digest
                 FROM task_query_task_members WHERE agent_id=?1 AND identity_incarnation=?2 AND task_id=?3",
            )
        })
        .transpose()?;
    let mut query = tx.prepare(
        "SELECT agent_id,identity_incarnation,family,record_id,revision
         FROM task_domain_records WHERE availability='pruned'",
    )?;
    let mut rows = query.query([])?;
    while let Some(row) = rows.next()? {
        let address = (|| -> Result<_> {
            let agent: String = row.get(0)?;
            let incarnation: i64 = row.get(1)?;
            let family = Family::parse(&row.get::<_, String>(2)?)?;
            let id: String = row.get(3)?;
            let revision: i64 = row.get(4)?;
            ensure!(!agent.is_empty() && !id.is_empty() && incarnation > 0 && revision > 0);
            Ok((agent, incarnation, family, id, revision))
        })();
        if let Some((agent, incarnation, family, id, revision)) =
            historical(address, &mut counts.skipped_records)?
        {
            let (reply, parent_turn) = if family == Family::Task {
                let relations = match &mut members {
                    Some(members) => members
                        .query(params![agent, incarnation, id])?
                        .next()?
                        .map(|member| pruned_task_relations(member, &id, counts))
                        .transpose()?,
                    None => None,
                };
                relations.unwrap_or_else(|| {
                    counts.incomplete_task_relation_prunes += 1;
                    (None, None)
                })
            } else {
                (None, None)
            };
            counts.tombstones += tx.execute(
                "INSERT INTO task_prune_tombstones
                 (agent_id,identity_incarnation,family,record_id,prune_revision,reply_message_id,parent_turn_id)
                 VALUES (?1,?2,?3,?4,?5,?6,?7)",
                params![agent, incarnation, family.name(), id, revision, reply, parent_turn],
            )?;
        }
    }
    Ok(())
}

fn pruned_task_relations(
    member: &Row<'_>,
    id: &str,
    counts: &mut Counts,
) -> Result<(Option<String>, Option<String>)> {
    let mut invalid_keys = 0;
    let reply = (|| -> Result<Option<String>> {
        let reply: Option<String> = member.get(0)?;
        if let Some(reply) = &reply {
            // Legacy membership writers only set a reply key for a completed
            // agent_message_wait. The old row does not retain Task kind.
            ensure!(!reply.is_empty() && member.get::<_, String>(2)? == "completed");
        }
        Ok(reply)
    })();
    let parent = (|| -> Result<Option<String>> {
        let parent: Option<String> = member.get(1)?;
        if let Some(parent) = &parent {
            let status =
                serde_json::from_value::<TaskStatus>(serde_json::Value::String(member.get(2)?))?;
            let content: String = member.get(3)?;
            let projection: String = member.get(4)?;
            ensure!(
                !parent.is_empty()
                    && [&content, &projection].into_iter().all(|digest| {
                        is_digest(digest) && !digest.bytes().any(|byte| byte.is_ascii_uppercase())
                    })
            );
            // Unlike replies, the legacy parent selector validated a sealed
            // header. Check the original tuple without persisting its digest.
            let accepted: Option<String> = member.get(5)?;
            let expected =
                canonical_command_digest(&(id, Some(parent), &status, &content, &projection))?;
            ensure!(accepted.as_ref() == Some(&expected));
        }
        Ok(parent)
    })();
    let reply = historical(reply, &mut invalid_keys)?.flatten();
    let parent = historical(parent, &mut invalid_keys)?.flatten();
    if invalid_keys != 0 {
        counts.incomplete_task_relation_prunes += 1;
    }
    Ok((reply, parent))
}

struct Scope {
    agent: String,
    incarnation: i64,
    seed: Option<String>,
}

fn bound_scope(row: &Row<'_>) -> Result<Option<Scope>> {
    let agent: String = row.get(0)?;
    let incarnation: i64 = row.get(1)?;
    let identity: AgentIdentityRecord = serde_json::from_str(&row.get::<_, String>(4)?)?;
    ensure!(!agent.is_empty() && incarnation > 0 && identity.agent_id == agent);
    if identity.incarnation != u64::try_from(incarnation)?
        || !matches!(
            identity.status,
            AgentRegistryStatus::Active | AgentRegistryStatus::Deleting
        )
    {
        return Ok(None);
    }
    let seed: Option<String> = row.get(3)?;
    match row.get::<_, String>(2)?.as_str() {
        "fresh_empty" => ensure!(seed.is_none()),
        "legacy_adopted" => ensure!(seed.as_ref().is_some_and(|id| !id.is_empty())),
        _ => anyhow::bail!("unknown historical Task binding"),
    }
    Ok(Some(Scope {
        agent,
        incarnation,
        seed,
    }))
}

fn backfill_bound_scopes(
    tx: &Transaction<'_>,
    counts: &mut Counts,
    has_scoped_transcript_relations: bool,
) -> Result<()> {
    let boundary: Option<String> = tx
        .query_row(
            "SELECT value FROM runtime_metadata WHERE key=?1",
            [UPGRADE_BOUNDARY_KEY],
            |r| r.get(0),
        )
        .optional()?;
    let mut query = tx.prepare(
        "WITH scopes AS (
           SELECT agent_id,identity_incarnation FROM agent_episode_continuity WHERE policy_version=1
           UNION
           SELECT agent_id,identity_incarnation FROM task_message_source_inventory WHERE origin='fixed'
         )
         SELECT s.agent_id,s.identity_incarnation,b.mode,b.seed_id,i.payload_json,
                m.agent_id IS NOT NULL,m.seed_id,m.query_inventory_id
         FROM scopes s
         JOIN agent_identities i ON i.agent_id=s.agent_id AND i.status IN ('active','deleting')
         LEFT JOIN agent_episode_continuity b ON b.agent_id=s.agent_id
           AND b.identity_incarnation=s.identity_incarnation AND b.policy_version=1
         LEFT JOIN task_message_source_inventory m ON m.agent_id=s.agent_id
           AND m.identity_incarnation=s.identity_incarnation AND m.origin='fixed'
         ORDER BY s.agent_id,s.identity_incarnation",
    )?;
    let mut rows = query.query([])?;
    while let Some(row) = rows.next()? {
        let has_fixed_source: bool = row.get(5)?;
        let scope = match historical(bound_scope(row), &mut counts.skipped_seeds)? {
            Some(Some(scope)) => scope,
            // Stale generations are neither evidence nor damaged current scopes.
            Some(None) => continue,
            None => {
                counts.skipped_source_gap_scopes += usize::from(has_fixed_source);
                continue;
            }
        };
        // A positive domain record is durable scope evidence in its own
        // right. Damage to a seed must not suppress a later committed write.
        backfill_current(tx, &scope, counts)?;
        if let Some(seed) = &scope.seed {
            if let Some((fixed, inventory)) = historical(
                fixed_candidates(tx, &scope, seed, boundary.as_deref()),
                &mut counts.skipped_seeds,
            )? {
                if let Some(inventory) = &inventory {
                    counts.transcript_prune_relations += backfill_fixed_transcript_prunes(
                        tx,
                        &scope,
                        inventory,
                        has_scoped_transcript_relations,
                    )?;
                }
                if has_fixed_source {
                    let proof = source_gap(row, seed, inventory.as_ref());
                    if historical(proof, &mut counts.skipped_source_gap_scopes)? == Some(true) {
                        counts.source_gap_tombstones += tx.execute(
                            "INSERT INTO task_output_source_gaps
                               (agent_id,identity_incarnation,family,reason)
                             VALUES (?1,?2,'message','sealed_unobserved')",
                            params![scope.agent, scope.incarnation],
                        )?;
                    }
                }
                for ((family, id), pair) in fixed {
                    if blocked(tx, &scope, family, &id, true)? {
                        counts.blocked += 1;
                        continue;
                    }
                    let proof =
                        recovery_proof(tx, seed, family, &id, pair).and_then(|(revision, pair)| {
                            validate_canonical(tx, &scope, family, &id, &pair)?;
                            Ok(revision)
                        });
                    if let Some(revision) = historical(proof, &mut counts.skipped_records)? {
                        counts.fixed += bind(tx, &scope, family, &id, revision)?;
                    }
                }
            } else {
                counts.skipped_source_gap_scopes += usize::from(has_fixed_source);
            }
        } else {
            // A fixed source marker cannot be vouched for by a fresh binding.
            counts.skipped_source_gap_scopes += usize::from(has_fixed_source);
        }
    }
    Ok(())
}

fn source_gap(row: &Row<'_>, seed: &str, inventory: Option<&Inventory>) -> Result<bool> {
    let inventory = inventory.context("fixed Message source has no checkpoint inventory")?;
    ensure!(
        row.get::<_, Option<String>>(6)?.as_deref() == Some(seed)
            && row.get::<_, Option<String>>(7)?.as_deref() == Some(inventory.id.as_str()),
        "fixed Message source does not match the bound seed and inventory"
    );
    if inventory.message_table_observed {
        return Ok(false);
    }
    ensure!(
        inventory.message_count == 0,
        "unobserved historical Message inventory contains members"
    );
    Ok(true)
}

type Pair = (String, String);
type Members = BTreeMap<(Family, String), Pair>;

fn backfill_current(tx: &Transaction<'_>, scope: &Scope, counts: &mut Counts) -> Result<()> {
    let mut query = tx.prepare_cached(
        "SELECT family,record_id,revision,content_digest,projection_digest
         FROM task_domain_records WHERE agent_id=?1 AND identity_incarnation=?2
         AND availability='present'",
    )?;
    let mut rows = query.query(params![scope.agent, scope.incarnation])?;
    while let Some(row) = rows.next()? {
        let read = (|| -> Result<_> {
            let family = Family::parse(&row.get::<_, String>(0)?)?;
            let id: String = row.get(1)?;
            let revision: i64 = row.get(2)?;
            ensure!(!id.is_empty() && revision > 0);
            Ok((family, id, revision, (row.get(3)?, row.get(4)?)))
        })();
        let Some((family, id, revision, pair)) = historical(read, &mut counts.skipped_records)?
        else {
            continue;
        };
        if blocked(tx, scope, family, &id, false)? {
            counts.blocked += 1;
            continue;
        }
        if historical(
            validate_canonical(tx, scope, family, &id, &pair),
            &mut counts.skipped_records,
        )?
        .is_some()
        {
            counts.current += bind(tx, scope, family, &id, revision)?;
        }
    }
    Ok(())
}

fn blocked(
    tx: &Transaction<'_>,
    scope: &Scope,
    family: Family,
    id: &str,
    fixed: bool,
) -> Result<bool> {
    // Both canonical IDs are globally unique. A fixed seed cannot claim a
    // key already known in another generation or explicitly absent here.
    Ok(tx.prepare_cached(
        "SELECT EXISTS(SELECT 1 FROM task_prune_tombstones WHERE family=?1 AND record_id=?2
          UNION ALL
          SELECT 1 FROM task_domain_records WHERE ?3 AND family=?1 AND record_id=?2
            AND (availability IN ('present','pruned') OR (agent_id=?4 AND identity_incarnation=?5)))",
    )?.query_row(params![family.name(), id, fixed, scope.agent, scope.incarnation], |r| r.get(0))?)
}

fn validate_canonical(
    tx: &Transaction<'_>,
    scope: &Scope,
    family: Family,
    id: &str,
    expected: &Pair,
) -> Result<()> {
    ensure!(is_digest(&expected.0) && is_digest(&expected.1));
    let (table, key, owner) = family.canonical();
    let projection = family.historical_projection(tx)?;
    let row: Option<Pair> = tx
        .prepare_cached(&format!(
            "SELECT payload_json,{projection} FROM {table}
             WHERE {key}=?1 AND {owner}=?2 AND identity_incarnation IS NULL"
        ))?
        .query_row(params![id, scope.agent], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    let (payload, projected) = row.context("missing or foreign historical Task body")?;
    ensure!(
        bytes_digest(payload.as_bytes()) == expected.0
            && bytes_digest(projected.as_bytes()) == expected.1,
        "historical Task body or projection drifted from proof"
    );
    match family {
        Family::Task => {
            let body = holon_storage::task::decode_task_payload(&payload)?;
            ensure!(body.agent_id == scope.agent && body.id == id);
        }
        Family::Result => {
            let body: TaskResultSettlementRecord = serde_json::from_str(&payload)?;
            ensure!(body.agent_id == scope.agent && body.result_identity == id);
        }
    }
    Ok(())
}

fn bind(
    tx: &Transaction<'_>,
    scope: &Scope,
    family: Family,
    id: &str,
    revision: i64,
) -> Result<usize> {
    let (table, key, owner) = family.canonical();
    let updated = tx
        .prepare_cached(&format!(
            "UPDATE {table} SET identity_incarnation=?3,task_publication_revision=?4
             WHERE {key}=?1 AND {owner}=?2 AND identity_incarnation IS NULL"
        ))?
        .execute(params![id, scope.agent, scope.incarnation, revision])?;
    ensure!(
        updated == 1,
        "canonical Task ownership changed during upgrade"
    );
    Ok(updated)
}

fn is_digest(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

// Keep the exact pre-v131 serialization and hash order local to the upgrade.
#[derive(Deserialize, Serialize)]
struct Checkpoint {
    policy_version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    query_inventory: Option<Inventory>,
    task_table_observed: bool,
    result_table_observed: bool,
    record_digests: BTreeMap<String, String>,
    projection_digests: BTreeMap<String, String>,
    unavailable_refs: BTreeSet<String>,
    terminal: Option<LegacyWindow>,
}

#[derive(Deserialize)]
struct Roots {
    task_domain_checkpoint: Checkpoint,
}

#[derive(Deserialize, Serialize)]
struct LegacyWindow {
    task_ids: Vec<String>,
    is_exhaustive: bool,
}

#[derive(Deserialize, Serialize, PartialEq, Eq)]
struct Inventory {
    id: String,
    agent_id: String,
    task_count: u64,
    message_count: u64,
    result_count: u64,
    task_table_observed: bool,
    message_table_observed: bool,
    result_table_observed: bool,
    metadata_digest: String,
}

fn fixed_candidates(
    tx: &Transaction<'_>,
    scope: &Scope,
    seed: &str,
    boundary: Option<&str>,
) -> Result<(Members, Option<Inventory>)> {
    let mut query = tx.prepare_cached(
        "SELECT agent_id,identity_incarnation,source_kind,boundary_id,import_required,roots_json
         FROM episode_continuity_seeds WHERE seed_id=?1 AND policy_version=1",
    )?;
    let mut rows = query.query([seed])?;
    let row = rows.next()?.context("bound historical Task seed missing")?;
    ensure!(row.get::<_, String>(0)? == scope.agent);
    ensure!(Some(row.get::<_, String>(3)?.as_str()) == boundary);
    let phase = match row.get::<_, String>(2)?.as_str() {
        source @ ("upgrade_identity" | "legacy_identity_import") => {
            ensure!(row.get::<_, Option<i64>>(1)? == Some(scope.incarnation));
            if source == "upgrade_identity" {
                "upgrade"
            } else {
                "legacy_import"
            }
        }
        source @ ("upgrade_unbound" | "legacy_state_import") => {
            ensure!(row.get::<_, Option<i64>>(1)?.is_none());
            if source == "upgrade_unbound" {
                "upgrade"
            } else {
                "legacy_import"
            }
        }
        _ => anyhow::bail!("unknown historical Task seed source"),
    };
    let initial: String = row.get(5)?;
    let imported: Option<(String, String)> = tx
        .prepare_cached(
            "SELECT roots_json,checkpoint_digest FROM episode_continuity_imports WHERE seed_id=?1",
        )?
        .query_row([seed], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    ensure!(!row.get::<_, bool>(4)? || imported.is_some());
    let mut phases = vec![(phase, initial.as_str())];
    if let Some((roots, digest)) = &imported {
        ensure!(is_digest(digest), "historical import digest is malformed");
        phases.push(("first_import", roots));
    }
    let captures: usize = tx
        .prepare_cached("SELECT count(*) FROM task_domain_captures WHERE seed_id=?1")?
        .query_row([seed], |r| r.get(0))?;
    ensure!(
        captures == phases.len(),
        "historical Task capture count differs"
    );

    let mut current = Members::new();
    let mut inventory = None;
    for (phase, roots) in phases {
        let Roots {
            task_domain_checkpoint: checkpoint,
        } = serde_json::from_str(roots)?;
        let expected: Option<String> = tx.prepare_cached(
            "SELECT metadata_digest FROM task_domain_captures WHERE seed_id=?1 AND capture_phase=?2",
        )?.query_row(params![seed, phase], |r| r.get(0)).optional()?;
        ensure!(
            checkpoint.policy_version == 1
                && expected.as_deref()
                    == Some(bytes_digest(&serde_json::to_vec(&checkpoint)?).as_str()),
            "historical Task checkpoint digest differs"
        );
        current.extend(eligible_members(tx, seed, phase, &checkpoint)?);
        if let Some(fixed) = checkpoint.query_inventory {
            ensure!(
                fixed.agent_id == scope.agent,
                "foreign historical Task inventory"
            );
            validate_inventory(tx, &fixed)?;
            inventory = Some(fixed);
        }
    }
    if let Some(inventory) = &inventory {
        add_inventory_members(tx, &inventory.id, &mut current)?;
    }
    Ok((current, inventory))
}

fn eligible_members(
    tx: &Transaction<'_>,
    seed: &str,
    phase: &str,
    checkpoint: &Checkpoint,
) -> Result<Members> {
    let mut members = Members::new();
    let mut query = tx.prepare_cached(
        "SELECT family,record_id,availability,content_digest,projection_digest
         FROM task_domain_eligibility WHERE seed_id=?1 AND capture_phase=?2",
    )?;
    let mut rows = query.query(params![seed, phase])?;
    let mut unavailable = 0;
    while let Some(row) = rows.next()? {
        let family = Family::parse(&row.get::<_, String>(0)?)?;
        let id: String = row.get(1)?;
        let key = format!(
            "{}:{id}",
            if family == Family::Task {
                "task"
            } else {
                "settlement"
            }
        );
        ensure!(!id.is_empty());
        match row.get::<_, String>(2)?.as_str() {
            "present" => {
                let pair: Pair = (row.get(3)?, row.get(4)?);
                ensure!(
                    is_digest(&pair.0)
                        && is_digest(&pair.1)
                        && checkpoint.record_digests.get(&key) == Some(&pair.0)
                        && checkpoint.projection_digests.get(&key) == Some(&pair.1),
                    "historical Task eligibility digest differs"
                );
                members.insert((family, id), pair);
            }
            "unavailable" => {
                ensure!(checkpoint.unavailable_refs.contains(&key));
                unavailable += 1;
            }
            _ => anyhow::bail!("unknown historical Task eligibility"),
        }
    }
    ensure!(
        members.len() == checkpoint.record_digests.len()
            && members.len() == checkpoint.projection_digests.len()
            && unavailable == checkpoint.unavailable_refs.len(),
        "historical Task eligibility count differs"
    );
    Ok(members)
}

fn validate_inventory(tx: &Transaction<'_>, inventory: &Inventory) -> Result<()> {
    ensure!(
        !inventory.id.is_empty()
            && inventory.id.len() <= 128
            && is_digest(&inventory.metadata_digest)
    );
    let manifest = tx
        .prepare_cached(
            "SELECT agent_id,task_count,message_count,result_count,task_observed,message_observed,
                result_observed,metadata_digest
         FROM task_query_fixed_manifests WHERE inventory_id=?1 AND sealed=1
           AND task_observed IN (0,1) AND message_observed IN (0,1) AND result_observed IN (0,1)",
        )?
        .query_row([&inventory.id], |r| {
            Ok(Inventory {
                id: inventory.id.clone(),
                agent_id: r.get(0)?,
                task_count: r.get(1)?,
                message_count: r.get(2)?,
                result_count: r.get(3)?,
                task_table_observed: r.get(4)?,
                message_table_observed: r.get(5)?,
                result_table_observed: r.get(6)?,
                metadata_digest: r.get(7)?,
            })
        })
        .optional()?;
    ensure!(
        manifest.as_ref() == Some(inventory),
        "historical Task inventory manifest differs"
    );

    let mut hash = Sha256::new();
    for (sql, expected) in [
        ("SELECT json_array(result_identity,task_id,content_digest,projection_digest) FROM task_query_fixed_results WHERE inventory_id=?1 ORDER BY result_identity", Some(inventory.result_count)),
        ("SELECT json_array(task_id,content_digest,projection_digest,reply_message_id,created_at,generation_created_at,generation_digest,parent_turn_id,task_status,header_digest) FROM task_query_fixed_tasks WHERE inventory_id=?1 ORDER BY task_id", Some(inventory.task_count)),
        ("SELECT json_array(evidence_id,message_id,message_seq,created_at,source_task_id,is_result,content_digest,fingerprint_json,message_status,running_created_at,running_generation_digest) FROM task_query_fixed_messages WHERE inventory_id=?1 ORDER BY evidence_id", Some(inventory.message_count)),
        ("SELECT json_array(family,record_id,related_turn_id,fingerprint_json) FROM task_query_fixed_input_members WHERE inventory_id=?1 ORDER BY family,record_id", None),
    ] {
        let mut query = tx.prepare_cached(sql)?;
        let mut rows = query.query([&inventory.id])?;
        let mut count = 0;
        while let Some(row) = rows.next()? {
            let value = row.get_ref(0)?.as_str()?;
            hash.update(u64::try_from(value.len())?.to_le_bytes());
            hash.update(value.as_bytes());
            count += 1;
        }
        ensure!(expected.is_none_or(|expected| count == expected), "historical Task inventory member count differs");
    }
    ensure!(
        format!("{:x}", hash.finalize()) == inventory.metadata_digest,
        "historical Task inventory member digest differs"
    );
    Ok(())
}

fn add_inventory_members(tx: &Transaction<'_>, id: &str, members: &mut Members) -> Result<()> {
    for (family, sql) in FAMILIES.into_iter().zip([
        "SELECT task_id,content_digest,projection_digest FROM task_query_fixed_tasks WHERE inventory_id=?1",
        "SELECT result_identity,content_digest,projection_digest FROM task_query_fixed_results WHERE inventory_id=?1",
    ]) {
        let mut query = tx.prepare_cached(sql)?;
        let mut rows = query.query([id])?;
        while let Some(row) = rows.next()? {
            let key: String = row.get(0)?;
            let pair: Pair = (row.get(1)?, row.get(2)?);
            ensure!(!key.is_empty() && is_digest(&pair.0) && is_digest(&pair.1));
            // The latest explicit fixed eligibility takes precedence over
            // the complete inventory, which originally supplied the tail.
            members.entry((family, key)).or_insert(pair);
        }
    }
    Ok(())
}

fn recovery_proof(
    tx: &Transaction<'_>,
    seed: &str,
    family: Family,
    id: &str,
    original: Pair,
) -> Result<(i64, Pair)> {
    let mut query = tx.prepare_cached(
        "SELECT revision,content_digest,projection_digest,fixed_content_digest,fixed_projection_digest
         FROM task_domain_seed_recovery_current WHERE seed_id=?1 AND family=?2 AND record_id=?3",
    )?;
    let mut rows = query.query(params![seed, family.name(), id])?;
    let Some(row) = rows.next()? else {
        return Ok((1, original));
    };
    let fixed: Pair = (row.get(3)?, row.get(4)?);
    let exact_origin: bool = tx
        .prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM task_domain_eligibility
         WHERE seed_id=?1 AND family=?2 AND record_id=?3 AND availability='present'
           AND content_digest=?4 AND projection_digest=?5)",
        )?
        .query_row(params![seed, family.name(), id, fixed.0, fixed.1], |r| {
            r.get(0)
        })?;
    let revision: i64 = row.get(0)?;
    ensure!(
        exact_origin && revision > 0,
        "historical Task recovery origin differs"
    );
    Ok((revision, (row.get(1)?, row.get(2)?)))
}

#[cfg(all(test, holon_lib_test_shard = "b"))]
#[path = "task_ownership_upgrade_tests.rs"]
mod tests;
