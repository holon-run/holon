//! Coherent Episode reads and explicit, immutable first-upgrade continuity.
//!
//! This module is staged with the D1 schema; it is not a general history loader.

#[cfg(test)]
pub(super) use holon_storage::schema::EPISODE_CONTINUITY_SCHEMA;

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use anyhow::{bail, ensure, Context, Result};
use chrono::{DateTime, Utc};
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{
    domain::execution_protocol::{ExecutionAttempt, ExecutionSourceIdentity},
    memory::refs::RuntimeRef,
    types::{
        AgentIdentityRecord, AgentRegistryStatus, AgentState, BriefRecord, ContextEpisodeRecord,
        MessageEnvelope, TaskRecord, ToolExecutionRecord, TurnRecord, WaitConditionRecord,
        WorkItemContinuationFrame, WorkItemRecord, WorkItemRefStatus, WorkItemState,
    },
};

use super::{
    episode_memory::{
        load_receipt, EpisodeMemoryInvocation, EpisodeMemoryKey, EpisodeMemoryReceipt,
    },
    repositories::decode_context_episode_payload,
    RuntimeDb,
};

use holon_storage::episode_continuity::{
    self as storage, bytes_digest, insert_legacy_binding_tx, load_continuity_binding,
    load_identity, seed_identity_digest, ContinuitySeed, EpisodeContinuityStorage, EpisodeRow,
    EPISODE_CONTINUITY_POLICY, UPGRADE_BOUNDARY_KEY,
};

pub(super) use storage::{
    ensure_fresh_episode_continuity_tx, validate_immutable_episode_upsert_tx,
};
pub(crate) use storage::{EpisodeContinuityBinding, EpisodeMemoryLoadScope, EpisodeSnapshotError};

#[cfg(test)]
use storage::{
    ensure_no_prior_binding, has_any_binding, member_content_digest, member_qualification_json,
    CandidatePayloadDigest, SeedIdentityDigest, LEGACY_EPISODE_RECENT_CANDIDATES,
};

const EPISODE_STORAGE: EpisodeContinuityStorage = EpisodeContinuityStorage;

#[path = "current_read_upgrade.rs"]
pub(super) mod current_upgrade;
#[path = "episode_snapshot_task.rs"]
pub(super) mod task_checkpoint;
#[path = "episode_snapshot_upgrade.rs"]
mod upgrade;
#[path = "episode_snapshot_work.rs"]
pub(super) mod work_checkpoint;

// Large legacy fixtures verify that adoption is not truncated at former caps.
#[cfg(all(test, holon_lib_test_shard = "b"))]
const CONTINUITY_MAX_RECORDS: usize = 65_536;
#[cfg(all(test, holon_lib_test_shard = "b"))]
const CONTINUITY_MAX_PAYLOAD_BYTES: usize = 64 * 1024 * 1024;
const CONTINUITY_MAX_REF_DEPTH: usize = 64;

#[derive(Debug, Clone)]
pub(crate) struct EpisodeMemoryCurrentSnapshot {
    pub identity: AgentIdentityRecord,
    pub state: Option<AgentState>,
    pub control_revision: Option<u64>,
    pub episodes: Vec<ContextEpisodeRecord>,
    pub has_more: bool,
    pub continuity: EpisodeContinuityBinding,
    pub receipt: Option<EpisodeMemoryReceipt>,
}

#[derive(Debug, Clone)]
pub(crate) enum EpisodeMemoryBootstrapSnapshot {
    Current(EpisodeMemoryCurrentSnapshot),
    Retired {
        requested_scope: EpisodeMemoryLoadScope,
        current_identity: Option<AgentIdentityRecord>,
        receipt: Option<EpisodeMemoryReceipt>,
    },
}

impl EpisodeMemoryBootstrapSnapshot {
    pub(crate) fn require_current(self) -> Result<EpisodeMemoryCurrentSnapshot> {
        match self {
            Self::Current(current) => Ok(current),
            Self::Retired { .. } => Err(EpisodeSnapshotError::RetiredScope.into()),
        }
    }
}

impl RuntimeDb {
    /// This fresh read transaction is also the receipt resolver's observation.
    /// Receipt absence alone never authorizes opening a mutation gate.
    pub(crate) fn load_episode_memory_snapshot(
        &self,
        scope: &EpisodeMemoryLoadScope,
        recent_limit: usize,
        witness: Option<(&EpisodeMemoryKey, &str, &EpisodeMemoryInvocation)>,
    ) -> Result<EpisodeMemoryBootstrapSnapshot> {
        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Deferred)?;
        let snapshot = load_episode_memory_snapshot_in(&transaction, scope, recent_limit, witness)?;
        transaction.commit()?;
        Ok(snapshot)
    }
}

pub(crate) fn load_episode_memory_snapshot_in(
    connection: &Connection,
    scope: &EpisodeMemoryLoadScope,
    recent_limit: usize,
    witness: Option<(&EpisodeMemoryKey, &str, &EpisodeMemoryInvocation)>,
) -> Result<EpisodeMemoryBootstrapSnapshot> {
    load_episode_memory_snapshot_inner(
        connection,
        scope,
        recent_limit,
        witness,
        crate::runtime::versioned_domain::ScopeLiveness::ActiveOnly,
    )
}
/// Bounded read by an already accepted original input receipt. It grants no new
/// Episode writer or activation permission to a Deleting identity.
pub(crate) fn load_episode_memory_for_input_recovery_in(
    connection: &Connection,
    scope: &EpisodeMemoryLoadScope,
    recent_limit: usize,
) -> Result<EpisodeMemoryBootstrapSnapshot> {
    load_episode_memory_snapshot_inner(
        connection,
        scope,
        recent_limit,
        None,
        crate::runtime::versioned_domain::ScopeLiveness::ActiveOrDeletingRecovery,
    )
}
fn load_episode_memory_snapshot_inner(
    connection: &Connection,
    scope: &EpisodeMemoryLoadScope,
    recent_limit: usize,
    witness: Option<(&EpisodeMemoryKey, &str, &EpisodeMemoryInvocation)>,
    liveness: crate::runtime::versioned_domain::ScopeLiveness,
) -> Result<EpisodeMemoryBootstrapSnapshot> {
    ensure!(
        !scope.agent_id.is_empty() && scope.identity_incarnation > 0,
        "invalid Episode scope"
    );
    // The first SELECT fixes the same snapshot for identity, receipt and payloads.
    let identity = load_identity(connection, &scope.agent_id)?;
    let receipt = if let Some((key, digest, invocation)) = witness {
        ensure!(
            key.agent_id == scope.agent_id
                && key.identity_incarnation == scope.identity_incarnation
                && !digest.is_empty(),
            "Episode witness does not match the requested scope"
        );
        load_receipt(connection, key, Some(digest), invocation)?
    } else {
        None
    };
    let Some(identity) = identity.filter(|identity| {
        identity.incarnation == scope.identity_incarnation && liveness.accepts(identity.status)
    }) else {
        return Ok(EpisodeMemoryBootstrapSnapshot::Retired {
            requested_scope: scope.clone(),
            current_identity: load_identity(connection, &scope.agent_id)?,
            receipt,
        });
    };
    let (state, control_revision) = load_state(connection, &scope.agent_id)?;
    validate_active_builder(connection, state.as_ref())?;
    let continuity = load_continuity_binding(connection, scope)?;
    let (episodes, has_more) = storage::recent_episode_window(
        connection,
        scope,
        &continuity,
        recent_limit,
        |turn_id, digest, invocation, episode| {
            let key = EpisodeMemoryKey {
                agent_id: scope.agent_id.clone(),
                identity_incarnation: scope.identity_incarnation,
                actual_dispatch_turn_id: turn_id,
            };
            let invocation = serde_json::from_str(invocation)?;
            let receipt = load_receipt(connection, &key, Some(digest), &invocation)?
                .context("qualified Episode receipt disappeared inside read snapshot")?;
            ensure!(
                receipt.outcome.finalized_episode_id.as_deref() == Some(episode.id.as_str()),
                "Episode receipt payload does not qualify its projection"
            );
            Ok(())
        },
    )?;
    Ok(EpisodeMemoryBootstrapSnapshot::Current(
        EpisodeMemoryCurrentSnapshot {
            identity,
            state,
            control_revision,
            episodes,
            has_more,
            continuity,
            receipt,
        },
    ))
}

fn load_state(
    connection: &Connection,
    agent_id: &str,
) -> Result<(Option<AgentState>, Option<u64>)> {
    let row = connection
        .query_row(
            "SELECT payload_json, control_revision FROM agent_states WHERE agent_id = ?1",
            [agent_id],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)),
        )
        .optional()?;
    row.map(|(payload, revision)| {
        let pending = super::current_query::pending_queue_count(connection, agent_id)?;
        let state = super::repositories::decode_agent_state_projection(&payload, pending)?;
        ensure!(
            state.id == agent_id,
            "State projection and payload disagree"
        );
        Ok((Some(state), Some(u64::try_from(revision)?)))
    })
    .unwrap_or(Ok((None, None)))
}

fn validate_active_builder(connection: &Connection, state: Option<&AgentState>) -> Result<()> {
    let Some(state) = state else {
        return Ok(());
    };
    let memory = &state.working_memory;
    ensure!(
        memory.active_episode_id.as_deref()
            == memory
                .active_episode_builder
                .as_ref()
                .map(|builder| builder.id.as_str()),
        "active Episode alias and builder disagree"
    );
    if let Some(builder) = memory.active_episode_builder.as_ref() {
        let archived = storage::episode_is_archived(connection, &builder.id)?;
        if archived {
            return Err(EpisodeSnapshotError::ActiveBuilderCollision {
                episode_id: builder.id.clone(),
            }
            .into());
        }
    }
    Ok(())
}

/// Fast canonical freshness check for an already-resident `ResidentEpisodes`
/// snapshot during same-owner `CoverageMiss` preparation (#5810). Avoids
/// scanning and decoding `context_episode_anchors.payload_json` when the
/// resident window still covers `recent_limit`, all resident anchor IDs remain
/// present (no out-of-band turn-deletion removal), and no newer finalized
/// episode exists outside the resident set.
pub(crate) fn verify_resident_episodes_current_in(
    connection: &Connection,
    scope: &EpisodeMemoryLoadScope,
    state: &AgentState,
    episodes: &crate::runtime::resident_state::ResidentEpisodes,
    recent_limit: usize,
) -> Result<Option<crate::runtime::resident_state::ResidentEpisodes>> {
    if !episodes.belongs_to(&scope.agent_id, scope.identity_incarnation) {
        return Ok(None);
    }
    if episodes.selected(recent_limit).is_err() && !episodes.is_exhaustive() {
        return Ok(None);
    }
    validate_active_builder(connection, Some(state))?;
    let _continuity = load_continuity_binding(connection, scope)?;
    let ids: Vec<&String> = episodes.resident_ids().collect();
    if !ids.is_empty() {
        let placeholders = (2..=ids.len() + 1)
            .map(|idx| format!("?{idx}"))
            .collect::<Vec<_>>()
            .join(",");
        let sql = format!(
            "SELECT COUNT(*) FROM context_episode_anchors
             WHERE agent_id = ?1 AND episode_id IN ({placeholders})"
        );
        let mut params_vec = Vec::with_capacity(ids.len() + 1);
        params_vec.push(rusqlite::types::Value::Text(scope.agent_id.clone()));
        for id in &ids {
            params_vec.push(rusqlite::types::Value::Text((*id).clone()));
        }
        let surviving: usize =
            connection.query_row(&sql, rusqlite::params_from_iter(params_vec), |row| {
                row.get::<_, usize>(0)
            })?;
        if surviving != ids.len() {
            return Ok(None);
        }
    }
    let latest_finalized: Option<String> = connection
        .query_row(
            "SELECT r.finalized_episode_id
             FROM episode_memory_results r
             JOIN context_episode_anchors e
               ON e.agent_id = r.agent_id AND e.episode_id = r.finalized_episode_id
             WHERE r.agent_id = ?1
               AND r.identity_incarnation = ?2
               AND r.phase_version = 'post_dispatch_memory/v1'
               AND r.finalized_episode_id IS NOT NULL
             ORDER BY r.rowid DESC
             LIMIT 1",
            params![scope.agent_id, i64::try_from(scope.identity_incarnation)?],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(latest_id) = latest_finalized {
        if episodes.get(&latest_id).is_none() {
            return Ok(None);
        }
    }
    Ok(Some(episodes.with_expanded_exhaustive_limit(recent_limit)))
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
struct EpisodeContinuityRoots {
    work_item_ids: BTreeSet<String>,
    source_refs: BTreeSet<String>,
    /// Exact canonical records, not a claim about their original incarnation.
    record_digests: BTreeMap<String, String>,
    unavailable_refs: BTreeSet<String>,
    /// Frozen by the same explicit legacy actor; absence is not observed None.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    work_domain_checkpoint: Option<work_checkpoint::WorkContinuityCheckpoint>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    task_domain_checkpoint: Option<task_checkpoint::TaskContinuityCheckpoint>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    scheduling_domain_checkpoint:
        Option<super::scheduling_snapshot::SchedulingContinuityCheckpoint>,
}

/// Called once inside migration v82, under the existing DB migration lease.
/// The boundary and each initial membership set are frozen in that transaction.
/// Existing Deleting scopes retain their admitted cleanup provenance; this does
/// not authorize activation or new input admission.
pub(super) fn capture_episode_continuity_upgrade_tx(
    tx: &Transaction<'_>,
    captured_at: DateTime<Utc>,
) -> Result<()> {
    if storage::read_upgrade_boundary(tx)?.is_some() {
        return Ok(());
    }
    task_checkpoint::queries::ensure_schema(tx)?;
    storage::insert_upgrade_boundary_tx(
        tx,
        &crate::ids::runtime_id("episode_cutover"),
        captured_at,
    )?;
    // Released name-accepted histories may lack an original source table.
    // Freeze only rows that exist at this exact upgrade checkpoint; the fixed
    // boundary below never recaptures a table or row introduced later.
    let tables = {
        let mut statement = tx.prepare("SELECT name FROM sqlite_master WHERE type='table'")?;
        let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
        rows.collect::<rusqlite::Result<BTreeSet<_>>>()?
    };
    let inventory_sources = [
        ("agent_identities", "SELECT agent_id FROM agent_identities"),
        ("agent_states", "SELECT agent_id FROM agent_states"),
        ("work_items", "SELECT agent_id FROM work_items WHERE state IN ('open', 'completing') OR EXISTS (SELECT 1 FROM json_each(work_items.payload_json, '$.work_refs') r WHERE json_extract(r.value, '$.status') = 'active')"),
        ("wait_conditions", "SELECT agent_id FROM wait_conditions WHERE status IN ('active', 'triggered')"),
        ("queue_entries", "SELECT agent_id FROM queue_entries WHERE status IN ('queued', 'dequeued', 'interrupted', 'interjected')"),
        ("tasks", "SELECT owner_agent_id FROM tasks WHERE status IN ('queued', 'running', 'cancelling')"),
        ("work_item_continuations", "SELECT agent_id FROM work_item_continuations WHERE state = 'active'"),
        ("task_result_settlements", "SELECT agent_id FROM task_result_settlements WHERE state != 'settled'"),
        ("execution_protocol_attempts", "SELECT agent_id FROM execution_protocol_attempts WHERE lifecycle_state != 'settled'"),
        ("execution_protocol_work_items", "SELECT agent_id FROM execution_protocol_work_items WHERE lifecycle_state != 'terminal'"),
        ("turn_records", "SELECT agent_id FROM turn_records WHERE json_extract(payload_json, '$.terminal') IS NULL"),
        ("timers", "SELECT agent_id FROM timers WHERE status IN ('active','scheduled')"),
        ("timer_wakes", "SELECT t.agent_id FROM timer_wakes w JOIN timers t ON t.timer_id=w.timer_id WHERE w.status='pending'"),
        ("external_triggers", "SELECT target_agent_id FROM external_triggers WHERE status='active'"),
    ];
    let queries = inventory_sources
        .into_iter()
        .filter_map(|(table, query)| {
            (tables.contains(table) && (table != "timer_wakes" || tables.contains("timers")))
                .then_some(query)
        })
        .collect::<Vec<_>>();
    let agent_ids = if queries.is_empty() {
        Vec::new()
    } else {
        let selected = format!("{} ORDER BY 1", queries.join(" UNION "));
        let mut statement = tx.prepare(&selected)?;
        let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    for agent_id in agent_ids {
        let identity = if tables.contains("agent_identities") {
            load_identity(tx, &agent_id)?
        } else {
            None
        };
        if identity
            .as_ref()
            .is_some_and(|identity| identity.status == AgentRegistryStatus::Deleted)
        {
            continue;
        }
        let roots = collect_live_episode_roots_with_schema(tx, &agent_id, Some(&tables))
            .with_context(|| format!("capture upgrade continuity roots for {agent_id}"))?;
        tracing::info!(
            agent_id,
            record_count = roots.record_digests.len(),
            "captured upgrade continuity root digests"
        );
        let seed = insert_seed_with_candidates_tx(
            tx,
            &agent_id,
            identity.as_ref(),
            if identity.is_some() {
                "upgrade_identity"
            } else {
                "upgrade_unbound"
            },
            &roots,
            false,
            captured_at,
            &[],
        )?;
        if tables.contains("context_episode_anchors") {
            EPISODE_STORAGE.capture_upgrade_episodes(
                tx,
                &agent_id,
                &seed.id,
                &roots.work_item_ids,
                &roots.source_refs,
            )?;
        }
        if let Some(identity) = identity.as_ref() {
            insert_legacy_binding_tx(tx, identity, &seed, captured_at)?;
        }
    }
    Ok(())
}

/// Historical SQL seed fixture, never a runtime import entrypoint.
#[cfg(test)]
pub(super) fn prepare_imported_identity_continuity_tx(
    tx: &Transaction<'_>,
    identity: &AgentIdentityRecord,
    captured_at: DateTime<Utc>,
) -> Result<()> {
    if identity.status == AgentRegistryStatus::Deleted {
        return Ok(());
    }
    if let Some(current) = load_identity(tx, &identity.agent_id)? {
        ensure!(
            current.incarnation == identity.incarnation,
            "legacy identity import conflicts with current namespace"
        );
        // Existing canonical identities were classified by the fixed migration.
        return Ok(());
    }
    ensure_no_prior_binding(tx, &identity.agent_id)?;
    let seed = match find_seed(tx, &identity.agent_id)? {
        Some(seed) => seed,
        None => {
            let roots = collect_live_episode_roots(tx, &identity.agent_id)?;
            let seed = insert_seed_tx(
                tx,
                &identity.agent_id,
                Some(identity),
                "legacy_identity_import",
                &roots,
                false,
                captured_at,
            )?;
            capture_members_tx(
                tx,
                &seed.id,
                "upgrade",
                &roots,
                all_episode_rows(tx, &identity.agent_id)?,
            )?;
            seed
        }
    };
    insert_legacy_binding_tx(tx, identity, &seed, captured_at)
}

#[cfg(test)]
pub(super) fn bind_unbound_episode_continuity_tx(
    tx: &Transaction<'_>,
    identity: &AgentIdentityRecord,
    bound_at: DateTime<Utc>,
) -> Result<bool> {
    EPISODE_STORAGE.bind_unbound_episode_continuity_tx(tx, identity, bound_at)
}

#[cfg(test)]
fn find_seed(connection: &Connection, agent_id: &str) -> Result<Option<ContinuitySeed>> {
    EPISODE_STORAGE.find_seed(connection, agent_id)
}

#[cfg(test)]
fn insert_seed_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    identity: Option<&AgentIdentityRecord>,
    source_kind: &str,
    roots: &EpisodeContinuityRoots,
    import_required: bool,
    captured_at: DateTime<Utc>,
) -> Result<ContinuitySeed> {
    let records = all_episode_rows(tx, agent_id)?;
    insert_seed_with_candidates_tx(
        tx,
        agent_id,
        identity,
        source_kind,
        roots,
        import_required,
        captured_at,
        &records,
    )
}

fn insert_seed_with_candidates_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    identity: Option<&AgentIdentityRecord>,
    source_kind: &str,
    roots: &EpisodeContinuityRoots,
    import_required: bool,
    captured_at: DateTime<Utc>,
    records: &[EpisodeRow],
) -> Result<ContinuitySeed> {
    let seed = EPISODE_STORAGE.insert_seed_tx(
        tx,
        agent_id,
        identity,
        source_kind,
        roots,
        import_required,
        captured_at,
        records,
    )?;
    Ok(seed)
}

#[cfg(test)]
fn continuity_roots_json(roots: &EpisodeContinuityRoots) -> Result<String> {
    EPISODE_STORAGE.continuity_roots_json(roots)
}

#[cfg(test)]
fn seed_candidate_payloads_json(
    candidates: &BTreeMap<&str, CandidatePayloadDigest>,
) -> Result<String> {
    EPISODE_STORAGE.seed_candidate_payloads_json(candidates)
}

#[cfg(test)]
fn seed_candidate_payloads(
    records: &[EpisodeRow],
) -> Result<BTreeMap<&str, CandidatePayloadDigest>> {
    EPISODE_STORAGE.seed_candidate_payloads(records)
}

#[cfg(test)]
fn member_has_explicit_ref(roots: &EpisodeContinuityRoots, id: &str) -> Result<bool> {
    EPISODE_STORAGE.member_has_explicit_ref(&roots.source_refs, id)
}

#[cfg(test)]
fn all_episode_rows(connection: &Connection, agent_id: &str) -> Result<Vec<EpisodeRow>> {
    let mut statement = connection.prepare(
        "SELECT e.payload_json, EXISTS (SELECT 1 FROM episode_memory_results r WHERE r.finalized_episode_id = e.episode_id)
         FROM context_episode_anchors e WHERE e.agent_id = ?1 ORDER BY e.ended_at DESC, e.started_at DESC, e.episode_id ASC",
    )?;
    let mut rows = statement.query([agent_id])?;
    let mut records = Vec::new();
    let mut bytes = 0usize;
    while let Some(row) = rows.next()? {
        let payload = row.get_ref(0)?.as_str()?;
        let receipted = row.get::<_, bool>(1)?;
        bytes = bytes.saturating_add(payload.len());

        records.push(EpisodeRow {
            record: decode_context_episode_payload(payload)?,
            payload: payload.to_owned(),
            receipted,
        });
    }
    Ok(records)
}

#[cfg(test)]
fn capture_members_tx(
    tx: &Transaction<'_>,
    seed_id: &str,
    phase: &str,
    roots: &EpisodeContinuityRoots,
    records: Vec<EpisodeRow>,
) -> Result<()> {
    let order = member_capture_order(&records)?;
    // Empty/singleton inputs use identity order without a workset.
    let ordered =
        (0..records.len()).map(|index| &records[order.get(index).copied().unwrap_or(index)]);
    let recent_ids = recent_episode_ids(ordered.clone());
    for row in ordered.filter(|row| !row.receipted) {
        let mut reasons = [""; 3];
        let mut reason_count = 0;
        if row
            .record
            .current_work_item_id
            .as_ref()
            .is_some_and(|id| roots.work_item_ids.contains(id))
        {
            reasons[reason_count] = "live_owner";
            reason_count += 1;
        }
        if member_has_explicit_ref(roots, &row.record.id)? {
            reasons[reason_count] = "explicit_live_ref";
            reason_count += 1;
        }
        if recent_ids.contains(&Some(row.record.id.as_str())) {
            reasons[reason_count] = "explicit_upgrade_recent_candidate";
            reason_count += 1;
        }
        let reasons = &mut reasons[..reason_count];
        if reasons.is_empty() {
            continue;
        }
        reasons.sort_unstable();
        tx.execute(
            "INSERT INTO episode_continuity_members (seed_id, capture_phase, episode_id, content_digest, qualification_json) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![seed_id, phase, row.record.id, rusqlite::types::ToSqlOutput::Borrowed(rusqlite::types::ValueRef::Text(&member_content_digest(row.payload.as_bytes()))), member_qualification_json(reasons)?],
        )?;
    }
    Ok(())
}

#[cfg(test)]
fn member_capture_order(records: &[EpisodeRow]) -> Result<Vec<usize>> {
    if records.len() < 2 {
        return Ok(Vec::new());
    }
    let mut order: Vec<usize> = (0..records.len()).collect();
    order.sort_unstable_by(|&left, &right| {
        records[right]
            .record
            .finalized_at
            .cmp(&records[left].record.finalized_at)
            .then_with(|| {
                records[right]
                    .record
                    .created_at
                    .cmp(&records[left].record.created_at)
            })
            .then_with(|| records[left].record.id.cmp(&records[right].record.id))
            .then_with(|| left.cmp(&right))
    });
    Ok(order)
}

#[cfg(test)]
fn recent_episode_ids<'a>(
    records: impl IntoIterator<Item = &'a EpisodeRow>,
) -> [Option<&'a str>; LEGACY_EPISODE_RECENT_CANDIDATES] {
    let mut ids = records
        .into_iter()
        .filter(|row| !row.receipted)
        .map(|row| row.record.id.as_str());
    std::array::from_fn(|_| ids.next())
}

#[derive(Default)]
struct ContinuityReferenceQueue {
    pending: VecDeque<(String, String, usize)>,
    queued: BTreeSet<(String, String)>,
    first_truncated: Option<(String, String, usize)>,
}

impl ContinuityReferenceQueue {
    fn push(&mut self, kind: &str, id: &str, depth: usize) -> bool {
        let key = (kind.to_owned(), id.to_owned());
        if self.queued.contains(&key) {
            return true;
        }
        if depth > CONTINUITY_MAX_REF_DEPTH {
            // A skipped edge is not visited: a later in-bound edge can still admit it.
            self.first_truncated.get_or_insert((key.0, key.1, depth));
            return false;
        }
        self.queued.insert(key.clone());
        self.pending.push_back((key.0, key.1, depth));
        true
    }

    fn warn_if_truncated(&self, agent_id: &str, closure: &str) {
        if let Some((kind, id, depth)) = &self.first_truncated {
            tracing::warn!(
                agent_id,
                closure,
                reference_kind = kind.as_str(),
                reference_id = id.as_str(),
                depth,
                max_depth = CONTINUITY_MAX_REF_DEPTH,
                "continuity reference depth truncated"
            );
        }
    }
}

#[derive(Default)]
struct RootCollector {
    roots: EpisodeContinuityRoots,
    references: ContinuityReferenceQueue,
    current_depth: usize,
    payload_bytes: usize,
}

impl RootCollector {
    fn reference(&mut self, kind: &str, id: &str) {
        if !id.is_empty() {
            self.references.push(kind, id, self.current_depth);
        }
    }

    fn work_item(&mut self, id: Option<&str>) -> bool {
        let Some(id) = id.filter(|id| !id.is_empty()) else {
            return false;
        };
        if !self.references.push("work_item", id, self.current_depth) {
            return false;
        }
        self.roots.work_item_ids.insert(id.to_owned());
        true
    }

    fn optional_ref(&mut self, kind: &str, id: Option<&str>) {
        if let Some(id) = id {
            self.reference(kind, id);
        }
    }

    fn source_ref(&mut self, value: &str) {
        let Ok(reference) = RuntimeRef::parse(value) else {
            return;
        };
        let edge = match &reference {
            RuntimeRef::Episode { id } => Some(("episode", id)),
            RuntimeRef::Message { id } => Some(("message", id)),
            RuntimeRef::Turn { id } => Some(("turn", id)),
            RuntimeRef::WorkItem { id } => {
                if !self.work_item(Some(id)) {
                    return;
                }
                None
            }
            RuntimeRef::Task { id } => Some(("task", id)),
            RuntimeRef::Brief { id } => Some(("brief", id)),
            RuntimeRef::ToolExecution { id, .. } => Some(("tool_execution", id)),
            RuntimeRef::AgentMemory { .. } | RuntimeRef::WorkspaceProfile { .. } => None,
        };
        // The explicit-ref inventory also qualifies Episodes; an omitted edge
        // must not select a body through that inventory instead.
        if edge.is_none_or(|(kind, id)| self.references.push(kind, id, self.current_depth)) {
            self.roots.source_refs.insert(reference.source_ref());
        }
    }

    fn digest(&mut self, kind: &str, id: &str, payload: &str) -> Result<()> {
        let key = format!("{kind}:{id}");
        if self.roots.record_digests.contains_key(&key) {
            return Ok(());
        }
        self.payload_bytes = self
            .payload_bytes
            .checked_add(payload.len())
            .context("continuity payload byte counter overflow; retain the SQLite backup and report this storage error before retrying")?;
        self.roots
            .record_digests
            .insert(key, bytes_digest(payload.as_bytes()));
        Ok(())
    }

    fn work_record(&mut self, record: &WorkItemRecord) {
        self.optional_ref("turn", record.turn_id.as_deref());
        self.optional_ref("wait", record.blocked_by_wait_id.as_deref());
        self.optional_ref("brief", record.result_brief_id.as_deref());
        for reference in record
            .work_refs
            .iter()
            .filter(|reference| reference.status == WorkItemRefStatus::Active)
        {
            if let Some(source_ref) = reference.source_ref.as_deref() {
                self.source_ref(source_ref);
            }
            self.source_ref(&reference.ref_id);
        }
        if let Some(intent) = record.completion_intent.as_ref() {
            self.optional_ref("turn", intent.source_turn_id.as_deref());
            self.optional_ref("message", intent.source_message_id.as_deref());
            self.optional_ref("brief", intent.result_brief_id.as_deref());
        }
    }

    fn task_record(&mut self, record: &TaskRecord) {
        self.work_item(record.effective_work_item_id());
        self.optional_ref("message", record.parent_message_id.as_deref());
        if let Some(detail) = record.detail.as_ref() {
            self.optional_ref(
                "turn",
                detail
                    .get("parent_turn_id")
                    .and_then(serde_json::Value::as_str),
            );
        }
    }

    fn wait_record(&mut self, record: &WaitConditionRecord) {
        self.work_item(record.work_item_id.as_deref());
        self.optional_ref("turn", record.turn_id.as_deref());
        self.optional_ref("message", record.trigger_message_id.as_deref());
        if let Some(source_ref) = record.subject_ref.as_deref() {
            self.source_ref(source_ref);
        }
        for source in &record.wake_sources {
            if let crate::types::WakeSource::TaskResult { task_id } = source {
                self.reference("task", task_id);
            }
        }
    }

    fn attempt_record(&mut self, record: &ExecutionAttempt) {
        self.optional_ref("attempt", record.recovery_of_attempt_id.as_deref());
        if let Some(work_item_id) = record.binding.work_item_id() {
            self.work_item(Some(work_item_id));
        }
        self.optional_ref("message", record.source_message_id.as_deref());
        self.optional_ref("turn", record.turn_id.as_deref());
        if let Some(fence) = record.admitted_fences.rejoin.as_ref() {
            self.reference("task", &fence.obligation_id);
            self.optional_ref("turn", fence.source.parent_turn_id());
        }
        match &record.source.identity {
            ExecutionSourceIdentity::QueueMessage { message_id }
            | ExecutionSourceIdentity::InternalFollowup { message_id } => {
                self.reference("message", message_id)
            }
            ExecutionSourceIdentity::TaskResult {
                task_id,
                result_message_id,
            }
            | ExecutionSourceIdentity::ChildResult {
                task_id,
                result_message_id,
                ..
            } => {
                self.reference("task", task_id);
                self.reference("message", result_message_id);
            }
            ExecutionSourceIdentity::TriggeredWait {
                wait_id,
                trigger_message_id,
                ..
            } => {
                self.reference("wait", wait_id);
                self.reference("message", trigger_message_id);
            }
            ExecutionSourceIdentity::WorkItemContinuation { work_item_id } => {
                self.work_item(Some(work_item_id));
            }
            ExecutionSourceIdentity::TargetedContinuation {
                source_work_item_id,
                target_work_item_id,
                ..
            } => {
                self.work_item(Some(source_work_item_id));
                self.work_item(Some(target_work_item_id));
            }
            ExecutionSourceIdentity::RuntimeRecovery { .. } => {}
        }
    }
}

/// Capture all canonical live owner/obligation roots before bounded payload reads.
/// The one-time closure follows by-ID references, not arbitrary message body text.
#[cfg(test)]
fn collect_live_episode_roots(
    connection: &Connection,
    agent_id: &str,
) -> Result<EpisodeContinuityRoots> {
    collect_live_episode_roots_with_schema(connection, agent_id, None)
}

// Only the fixed upgrade actor supplies a table inventory. Current readers
// remain strict; malformed existing rows are never skipped.
fn collect_live_episode_roots_with_schema(
    connection: &Connection,
    agent_id: &str,
    tables: Option<&BTreeSet<String>>,
) -> Result<EpisodeContinuityRoots> {
    let mut collector = RootCollector::default();
    let state = if root_table_available(tables, "agent_states") {
        load_state(connection, agent_id)?.0
    } else {
        None
    };
    if let Some(state) = state {
        let payload: String = connection.query_row(
            "SELECT payload_json FROM agent_states WHERE agent_id = ?1",
            [agent_id],
            |row| row.get(0),
        )?;
        collector.digest("state", agent_id, &payload)?;
        collector.work_item(state.current_work_item_id.as_deref());
        collector.work_item(state.current_turn_work_item_id.as_deref());
        collector.work_item(
            state
                .working_memory
                .current_working_memory
                .current_work_item_id
                .as_deref(),
        );
        collector.optional_ref("turn", state.current_turn_id.as_deref());
        if let Some(binding) = state.current_execution_binding.as_ref() {
            collector.work_item(binding.work_item_id.as_deref());
            collector.work_item(
                binding
                    .owner
                    .as_ref()
                    .and_then(crate::types::TurnOwner::work_item_id),
            );
            collector.reference("message", &binding.source_message_id);
            collector.reference("turn", &binding.turn_id);
        }
        if let Some(builder) = state.working_memory.active_episode_builder.as_ref() {
            collector.work_item(builder.current_work_item_id.as_deref());
            for id in &builder.source_turn_ids {
                collector.reference("turn", id);
            }
        }
    }
    visit_root_payloads(connection, tables, "work_items", "SELECT payload_json FROM work_items WHERE agent_id = ?1 AND (state IN ('open', 'completing') OR EXISTS (SELECT 1 FROM json_each(work_items.payload_json, '$.work_refs') r WHERE json_extract(r.value, '$.status') = 'active'))", agent_id, |payload| {
        let record: WorkItemRecord = serde_json::from_str(&payload)?;
        ensure!(record.agent_id == agent_id, "WorkItem scope projection mismatch");
        collector.digest("work_item", &record.id, &payload)?;
        if matches!(record.state, WorkItemState::Open | WorkItemState::Completing) { collector.work_item(Some(&record.id)); }
        // Even a terminal owner's explicitly Active references remain roots.
        collector.work_record(&record);
        Ok(())
    })?;
    visit_root_payloads(
        connection,
        tables,
        "work_item_continuations",
        "SELECT payload_json FROM work_item_continuations WHERE agent_id = ?1 AND state = 'active'",
        agent_id,
        |payload| {
            let record: WorkItemContinuationFrame = serde_json::from_str(&payload)?;
            ensure!(
                record.agent_id == agent_id,
                "continuation scope projection mismatch"
            );
            collector.digest("continuation", &record.id, &payload)?;
            collector.work_item(Some(&record.suspended_work_item_id));
            collector.work_item(Some(&record.active_work_item_id));
            collector.optional_ref("turn", record.turn_id.as_deref());
            Ok(())
        },
    )?;
    visit_root_payloads(connection, tables, "wait_conditions", "SELECT payload_json FROM wait_conditions WHERE agent_id = ?1 AND status IN ('active', 'triggered')", agent_id, |payload| {
        let record: WaitConditionRecord = serde_json::from_str(&payload)?;
        ensure!(record.agent_id == agent_id, "wait scope projection mismatch");
        collector.digest("wait", &record.id, &payload)?;
        collector.wait_record(&record);
        Ok(())
    })?;
    visit_root_payloads(connection, tables, "tasks", "SELECT payload_json FROM tasks WHERE owner_agent_id = ?1 AND status IN ('queued', 'running', 'cancelling')", agent_id, |payload| {
        let record: TaskRecord = serde_json::from_str(&payload)?;
        ensure!(record.agent_id == agent_id, "task scope projection mismatch");
        collector.digest("task", &record.id, &payload)?;
        collector.task_record(&record);
        Ok(())
    })?;
    // No terminal_reentry shortcut: queue/settlement/attempt references prove the
    // terminal task's remaining obligation, regardless of that historical flag.
    visit_root_payloads(connection, tables, "task_result_settlements", "SELECT payload_json FROM task_result_settlements WHERE agent_id = ?1 AND state IN ('persisted_pending', 'caller_admitted')", agent_id, |payload| {
        let record: super::task_result_settlement::TaskResultSettlementRecord = serde_json::from_str(&payload)?;
        ensure!(record.agent_id == agent_id, "settlement scope projection mismatch");
        collector.digest("settlement", &record.result_identity, &payload)?;
        collector.work_item(record.work_item_id.as_deref());
        collector.reference("task", &record.task_id);
        collector.reference("message", &record.message_id);
        collector.optional_ref("turn", record.source.parent_turn_id());
        Ok(())
    })?;
    visit_root_payloads(connection, tables, "execution_protocol_attempts", "SELECT payload_json FROM execution_protocol_attempts WHERE agent_id = ?1 AND lifecycle_state != 'settled'", agent_id, |payload| {
        let record: ExecutionAttempt = serde_json::from_str(&payload)?;
        ensure!(record.agent_id == agent_id, "execution attempt scope projection mismatch");
        if let Some(tables) = tables {
            if quarantined_unstarted_claim_is_closed(connection, &record, tables)? {
                return Ok(());
            }
        }
        collector.digest("attempt", &record.attempt_id, &payload)?;
        collector.attempt_record(&record);
        Ok(())
    })?;
    if root_table_available(tables, "execution_protocol_work_items") {
        let mut statement = connection.prepare("SELECT work_item_id, lifecycle_state, payload_json FROM execution_protocol_work_items WHERE agent_id = ?1 AND lifecycle_state != 'terminal'")?;
        let records = statement.query_map([agent_id], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })?;
        for row in records {
            let (id, lifecycle_state, payload) = row?;
            collector.digest("work_execution", &id, &payload)?;
            collector.work_item(Some(&id));
            // Historical snapshot migrations run before migration 118.
            if tables.is_some() && lifecycle_state == "in_flight" {
                let legacy: serde_json::Value = serde_json::from_str(&payload)?;
                collector.optional_ref("attempt", legacy["state"]["attempt_id"].as_str());
                continue;
            }
            let record: crate::domain::execution_protocol::WorkItemExecutionRecord =
                serde_json::from_str(&payload)?;
            use crate::domain::execution_protocol::WorkItemExecutionState;
            match record.state {
                WorkItemExecutionState::Runnable { recovery_ref, .. } => {
                    if let Some(source_ref) = recovery_ref {
                        collector.source_ref(&source_ref);
                    }
                }
                WorkItemExecutionState::Waiting { wait, .. } => {
                    collector.reference("wait", &wait.wait_id)
                }
                WorkItemExecutionState::Paused { .. } | WorkItemExecutionState::Terminal { .. } => {
                }
            }
        }
    }
    if root_table_available(tables, "queue_entries") {
        let mut statement = connection.prepare("SELECT message_id, payload_json FROM queue_entries WHERE agent_id = ?1 AND status IN ('queued', 'interrupted', 'dequeued', 'interjected')")?;
        for row in statement.query_map([agent_id], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })? {
            let (id, payload) = row?;
            collector.digest("queue", &id, &payload)?;
            collector.reference("message", &id);
        }
    }
    visit_root_payloads(connection, tables, "turn_records", "SELECT payload_json FROM turn_records WHERE agent_id = ?1 AND json_extract(payload_json, '$.terminal') IS NULL", agent_id, |payload| {
        let record: TurnRecord = serde_json::from_str(&payload)?;
        collector.reference("turn", &record.turn_id);
        Ok(())
    })?;
    expand_episode_root_refs(connection, agent_id, &mut collector, tables)?;
    collector.references.warn_if_truncated(agent_id, "episode");
    let (work, input_digests) = work_checkpoint::capture(
        connection,
        agent_id,
        tables,
        &collector.roots,
        collector.payload_bytes,
        true,
    )?;
    // D4 owning refs qualify D3 bodies, but must not widen D1 Episode ownership
    // or explicit-live-ref membership through Brief/Turn owner back-edges.
    collector.roots.record_digests = input_digests;
    collector.roots.work_domain_checkpoint = Some(work);
    collector.roots.task_domain_checkpoint = Some(task_checkpoint::capture(
        connection,
        agent_id,
        tables,
        &collector.roots,
    )?);
    collector.roots.scheduling_domain_checkpoint =
        Some(super::scheduling_snapshot::capture_fixed_checkpoint_on(
            connection, agent_id, tables, None,
        )?);
    Ok(collector.roots)
}

// A quarantined pre-Turn claim has no remaining admission or recovery owner.
// An independent current reference still resolves it through the strict closure.
fn quarantined_unstarted_claim_is_closed(
    connection: &Connection,
    attempt: &ExecutionAttempt,
    tables: &BTreeSet<String>,
) -> Result<bool> {
    if [
        "turn_records",
        "conversation_input_assignments",
        "execution_protocol_attempts",
        "agent_states",
        "queue_entries",
        "messages",
        "execution_protocol_outcomes",
    ]
    .iter()
    .any(|table| !tables.contains(*table))
    {
        return Ok(false);
    }
    use crate::domain::execution_protocol::{ExecutionAttemptState, TurnInterruption, TurnOutcome};
    if attempt.state != ExecutionAttemptState::Interrupted || attempt.run_id.is_some() {
        return Ok(false);
    }
    let (Some(source), Some(turn), Some(outcome_id)) = (
        attempt.source_message_id.as_deref(),
        attempt.turn_id.as_deref(),
        attempt.terminal_outcome_id.as_deref(),
    ) else {
        return Ok(false);
    };
    if !matches!(&attempt.source.identity,
        ExecutionSourceIdentity::QueueMessage { message_id }
            | ExecutionSourceIdentity::InternalFollowup { message_id } if message_id == source)
    {
        return Ok(false);
    }
    let has_owner: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM turn_records WHERE turn_id=?1)
            OR EXISTS(SELECT 1 FROM conversation_input_assignments WHERE message_id=?2)
            OR EXISTS(SELECT 1 FROM execution_protocol_attempts WHERE agent_id=?3 AND recovery_of_attempt_id=?4)",
        params![turn, source, attempt.agent_id, attempt.attempt_id], |r|r.get(0),
    )?;
    if has_owner {
        return Ok(false);
    }
    if let Some(state) = load_state(connection, &attempt.agent_id)?.0 {
        if state.current_turn_id.as_deref() == Some(turn)
            || state
                .current_execution_binding
                .as_ref()
                .is_some_and(|binding| {
                    binding.activation_id.as_deref() == Some(attempt.attempt_id.as_str())
                        || binding.turn_id == turn
                        || binding.source_message_id == source
                })
        {
            return Ok(false);
        }
    }
    let queue: Option<(String, String)> = connection
        .query_row(
            "SELECT status,payload_json FROM queue_entries WHERE agent_id=?1 AND message_id=?2",
            params![attempt.agent_id, source],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((status, payload)) = queue else {
        return Ok(false);
    };
    let queue: crate::types::QueueEntryRecord = serde_json::from_str(&payload)?;
    ensure!(
        queue.agent_id == attempt.agent_id
            && queue.message_id == source
            && serde_json::to_value(&queue.status)?.as_str() == Some(status.as_str()),
        "quarantined claim Queue projection mismatch"
    );
    if queue.status != crate::types::QueueEntryStatus::Quarantined {
        return Ok(false);
    }
    let message: Option<String> = connection
        .query_row(
            "SELECT payload_json FROM messages WHERE agent_id=?1 AND evidence_id=?2",
            params![attempt.agent_id, source],
            |r| r.get(0),
        )
        .optional()?;
    let Some(message) = message else {
        return Ok(false);
    };
    let message: MessageEnvelope = serde_json::from_str(&message)?;
    ensure!(
        message.agent_id == attempt.agent_id && message.id == source,
        "quarantined claim Message projection mismatch"
    );
    if message.turn_id.as_deref() != Some(turn)
        || message.message_seq != Some(attempt.source.generation)
        || attempt.admitted_fences.source_revision != attempt.source.generation
    {
        return Ok(false);
    }
    let outcome: Option<String> = connection.query_row(
        "SELECT payload_json FROM execution_protocol_outcomes WHERE agent_id=?1 AND attempt_id=?2 AND outcome_id=?3",
        params![attempt.agent_id,attempt.attempt_id,outcome_id], |r|r.get(0),
    ).optional()?;
    let Some(outcome) = outcome else {
        return Ok(false);
    };
    let outcome = crate::runtime_db::outcome_reads::decode_outcome_payload(&outcome)?;
    ensure!(
        outcome.attempt_id == attempt.attempt_id && outcome.outcome_id == outcome_id,
        "quarantined claim Outcome projection mismatch"
    );
    Ok(attempt.binding.matches_agent_partition(&attempt.agent_id)
        && outcome.outcome.matches_binding(&attempt.binding)
        && outcome.outcome.model_turn().is_some_and(|turn| {
            matches!(
                turn.outcome,
                TurnOutcome::Interrupted {
                    interruption: TurnInterruption::Interrupted { .. }
                }
            )
        }))
}

fn root_table_available(tables: Option<&BTreeSet<String>>, table: &str) -> bool {
    tables.is_none_or(|tables| tables.contains(table))
}

fn visit_root_payloads(
    connection: &Connection,
    tables: Option<&BTreeSet<String>>,
    table: &str,
    sql: &str,
    agent_id: &str,
    mut visit: impl FnMut(&str) -> Result<()>,
) -> Result<()> {
    if !root_table_available(tables, table) {
        return Ok(());
    }
    let mut statement = connection.prepare(sql)?;
    let mut rows = statement.query([agent_id])?;
    while let Some(row) = rows.next()? {
        visit(row.get_ref(0)?.as_str()?)?;
    }
    Ok(())
}
#[cfg(test)]

fn payloads(connection: &Connection, sql: &str, agent_id: &str) -> Result<Vec<String>> {
    let mut statement = connection.prepare(sql)?;
    let rows = statement.query_map([agent_id], |row| row.get::<_, String>(0))?;
    let mut payloads = Vec::new();
    for row in rows {
        let payload = row?;
        payloads.push(payload);
    }
    Ok(payloads)
}

fn expand_episode_root_refs(
    connection: &Connection,
    agent_id: &str,
    collector: &mut RootCollector,
    tables: Option<&BTreeSet<String>>,
) -> Result<()> {
    while let Some((kind, id, depth)) = collector.references.pending.pop_front() {
        collector.current_depth = depth.saturating_add(1);
        let (table, sql) = match kind.as_str() {
            "work_item" => ("work_items", "SELECT payload_json FROM work_items WHERE agent_id = ?1 AND work_item_id = ?2"),
            "task" => ("tasks", "SELECT payload_json FROM tasks WHERE owner_agent_id = ?1 AND task_id = ?2"),
            "wait" => ("wait_conditions", "SELECT payload_json FROM wait_conditions WHERE agent_id = ?1 AND wait_condition_id = ?2"),
            "message" => ("messages", "SELECT payload_json FROM messages WHERE agent_id = ?1 AND evidence_id = ?2"),
            "turn" => ("turn_records", "SELECT payload_json FROM turn_records WHERE agent_id = ?1 AND turn_id = ?2"),
            "brief" => ("briefs", "SELECT payload_json FROM briefs WHERE agent_id = ?1 AND evidence_id = ?2"),
            "tool_execution" => ("tool_executions", "SELECT payload_json FROM tool_executions WHERE agent_id = ?1 AND evidence_id = ?2"),
            "episode" => ("context_episode_anchors", "SELECT payload_json FROM context_episode_anchors WHERE agent_id = ?1 AND episode_id = ?2"),
            "attempt" => ("execution_protocol_attempts", "SELECT payload_json FROM execution_protocol_attempts WHERE agent_id = ?1 AND attempt_id = ?2"),
            _ => bail!("unsupported canonical continuity reference: {kind}"),
        };
        if !root_table_available(tables, table) {
            collector
                .roots
                .unavailable_refs
                .insert(format!("{kind}:{id}"));
            continue;
        }
        let payload: Option<String> = connection
            .query_row(sql, params![agent_id, id], |row| row.get(0))
            .optional()?;
        let Some(payload) = payload else {
            collector
                .roots
                .unavailable_refs
                .insert(format!("{kind}:{id}"));
            continue;
        };
        collector.digest(&kind, &id, &payload)?;
        match kind.as_str() {
            "work_item" => {
                let record: WorkItemRecord = serde_json::from_str(&payload)?;
                ensure!(
                    record.agent_id == agent_id && record.id == id,
                    "WorkItem continuity projection mismatch"
                );
                collector.work_record(&record);
            }
            "task" => {
                let record: TaskRecord = serde_json::from_str(&payload)?;
                ensure!(
                    record.agent_id == agent_id && record.id == id,
                    "task continuity projection mismatch"
                );
                collector.task_record(&record);
            }
            "wait" => {
                let record: WaitConditionRecord = serde_json::from_str(&payload)?;
                ensure!(
                    record.agent_id == agent_id && record.id == id,
                    "wait continuity projection mismatch"
                );
                // A terminal Wait is evidence, not another live continuation.
                if tables.is_none()
                    || matches!(
                        record.status,
                        crate::types::WaitConditionStatus::Active
                            | crate::types::WaitConditionStatus::Triggered
                    )
                {
                    collector.wait_record(&record);
                }
            }
            "attempt" => {
                let record: ExecutionAttempt = serde_json::from_str(&payload)?;
                ensure!(
                    record.agent_id == agent_id && record.attempt_id == id,
                    "attempt continuity projection mismatch"
                );
                collector.attempt_record(&record);
            }
            "message" => {
                let message: MessageEnvelope = serde_json::from_str(&payload)?;
                ensure!(
                    message.agent_id == agent_id && message.id == id,
                    "message continuity projection mismatch"
                );
                if let Ok(Some((source_turn_id, source_message_id, terminal_kind))) =
                    crate::runtime::provider_recovery::continuity_sources(&message)
                {
                    match collect_provider_recovery_refs(
                        connection,
                        &message,
                        &source_turn_id,
                        &source_message_id,
                        terminal_kind,
                        collector,
                    ) {
                        Ok(()) => {}
                        Err(error)
                            if tables.is_some()
                                && error.is::<ProviderRecoveryContinuityMismatch>() =>
                        {
                            // Freeze the rejected Message, not its asserted owners.
                            // Runtime admission must still reject this old directive.
                            continue;
                        }
                        Err(error) => return Err(error),
                    }
                }
                collector.work_item(message.work_item_id.as_deref());
                // A preallocated/replay hint grants no old Turn. Historical
                // schemas without assignments have no proven owning edge.
                if root_table_available(tables, "conversation_input_assignments") {
                    let assigned: Option<(String, String)> = connection
                        .query_row(
                            "SELECT agent_id,turn_id FROM conversation_input_assignments WHERE message_id=?1",
                            [&message.id],
                            |row| Ok((row.get(0)?, row.get(1)?)),
                        )
                        .optional()?;
                    if let Some((assigned_agent, turn_id)) = assigned {
                        ensure!(
                            assigned_agent == agent_id,
                            "message continuity assignment scope mismatch"
                        );
                        collector.reference("turn", &turn_id);
                    }
                }
                collector.optional_ref("task", message.task_id.as_deref());
                for source_ref in message.source_refs.values() {
                    collector.source_ref(source_ref);
                }
            }
            "turn" => {
                let turn: TurnRecord = serde_json::from_str(&payload)?;
                ensure!(
                    turn.agent_id == agent_id && turn.turn_id == id,
                    "turn continuity projection mismatch"
                );
                collector.work_item(turn.current_work_item_id.as_deref());
                collector.work_item(
                    turn.owner
                        .as_ref()
                        .and_then(crate::types::TurnOwner::work_item_id),
                );
                for id in turn.input_message_ids {
                    collector.reference("message", &id);
                }
                for id in turn.tool_execution_ids {
                    collector.reference("tool_execution", &id);
                }
                for id in turn.produced_brief_ids {
                    collector.reference("brief", &id);
                }
                for id in turn.completed_work_item_ids {
                    collector.work_item(Some(&id));
                }
                for id in turn.waiting_condition_ids {
                    collector.reference("wait", &id);
                }
            }
            "brief" => {
                let brief: BriefRecord = serde_json::from_str(&payload)?;
                ensure!(
                    brief.agent_id == agent_id && brief.id == id,
                    "brief continuity projection mismatch"
                );
                collector.work_item(brief.work_item_id.as_deref());
                collector.optional_ref("turn", brief.turn_id.as_deref());
                collector.optional_ref("message", brief.related_message_id.as_deref());
                collector.optional_ref("task", brief.related_task_id.as_deref());
            }
            "tool_execution" => {
                let record: ToolExecutionRecord = serde_json::from_str(&payload)?;
                ensure!(
                    record.agent_id == agent_id && record.id == id,
                    "tool continuity projection mismatch"
                );
                let historical_annotation = match tables {
                    Some(tables) => upgrade::tool_work_is_terminal_annotation(
                        connection, agent_id, &record, tables,
                    )?,
                    None => false,
                };
                if !historical_annotation {
                    collector.work_item(record.work_item_id.as_deref());
                }
                collector.optional_ref("turn", record.turn_id.as_deref());
            }
            "episode" => {
                let record = decode_context_episode_payload(&payload)?;
                ensure!(
                    record.agent_id == agent_id && record.id == id,
                    "Episode continuity projection mismatch"
                );
                for source_ref in record.source_refs {
                    collector.source_ref(&source_ref);
                }
                for id in record.source_turn_ids {
                    collector.reference("turn", &id);
                }
            }
            _ => unreachable!("canonical continuity reference matched above"),
        }
    }
    Ok(())
}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
struct ProviderRecoveryContinuityMismatch(&'static str);

// Trusted directive fields are raw IDs, unlike generic RuntimeRef source values.
// Resolve their canonical linkage on this same migration/import read snapshot.
fn collect_provider_recovery_refs(
    connection: &Connection,
    recovery: &MessageEnvelope,
    source_turn_id: &str,
    source_message_id: &str,
    terminal_kind: crate::types::TurnTerminalKind,
    collector: &mut RootCollector,
) -> Result<()> {
    let source_message_payload: String = connection
        .query_row(
            "SELECT payload_json FROM messages WHERE agent_id = ?1 AND evidence_id = ?2",
            params![recovery.agent_id, source_message_id],
            |row| row.get(0),
        )
        .context("provider recovery continuity source message is missing")?;
    let source_message: MessageEnvelope = serde_json::from_str(&source_message_payload)?;
    let source_turn_payload: String = connection
        .query_row(
            "SELECT payload_json FROM turn_records WHERE agent_id = ?1 AND turn_id = ?2",
            params![recovery.agent_id, source_turn_id],
            |row| row.get(0),
        )
        .context("provider recovery continuity source turn is missing")?;
    let source_turn: TurnRecord = serde_json::from_str(&source_turn_payload)?;
    ensure!(
        source_message.agent_id == recovery.agent_id
            && source_message.id == source_message_id
            && source_turn.agent_id == recovery.agent_id
            && source_turn.turn_id == source_turn_id,
        "provider recovery continuity source projection mismatch"
    );
    ensure!(
        source_message.turn_id.as_deref() == Some(source_turn_id)
            && source_turn
                .trigger
                .as_ref()
                .and_then(|trigger| trigger.message_id.as_deref())
                == Some(source_message_id)
            && source_turn.terminal.as_ref().map(|terminal| terminal.kind) == Some(terminal_kind),
        ProviderRecoveryContinuityMismatch("provider recovery continuity source linkage mismatch")
    );
    let mut statement = connection.prepare(
        "SELECT a.payload_json FROM execution_protocol_attempts a
         WHERE a.agent_id = ?1 AND a.lifecycle_state IN ('settled', 'interrupted')
           AND json_extract(a.payload_json, '$.source_message_id') = ?2
           AND json_extract(a.payload_json, '$.turn_id') = ?3
           AND EXISTS (SELECT 1 FROM execution_protocol_outcomes o
             WHERE o.agent_id = a.agent_id AND o.attempt_id = a.attempt_id
               AND o.outcome_id = a.terminal_outcome_id)",
    )?;
    let rows = statement.query_map(
        params![recovery.agent_id, source_message_id, source_turn_id],
        |row| row.get::<_, String>(0),
    )?;
    let mut predecessors = rows.collect::<rusqlite::Result<Vec<_>>>()?;
    ensure!(
        predecessors.len() == 1,
        ProviderRecoveryContinuityMismatch(
            "provider recovery continuity predecessor is missing or ambiguous"
        )
    );
    let predecessor: ExecutionAttempt = serde_json::from_str(&predecessors.remove(0))?;
    ensure!(
        predecessor.agent_id == recovery.agent_id
            && predecessor
                .binding
                .matches_agent_partition(&recovery.agent_id),
        "provider recovery continuity predecessor scope mismatch"
    );
    let owner = predecessor.turn_owner();
    ensure!(
        predecessor.source_message_id.as_deref() == Some(source_message_id)
            && predecessor.turn_id.as_deref() == Some(source_turn_id)
            && source_turn.owner.as_ref() == Some(&owner)
            && recovery.work_item_id.as_deref() == owner.work_item_id(),
        ProviderRecoveryContinuityMismatch("provider recovery continuity binding mismatch")
    );
    collector.reference("attempt", &predecessor.attempt_id);
    collector.reference("turn", source_turn_id);
    collector.reference("message", source_message_id);
    Ok(())
}

#[cfg(holon_lib_test_shard = "b")]
#[cfg(test)]
mod tests;

#[cfg(holon_lib_test_shard = "b")]
#[cfg(test)]
#[path = "episode_snapshot_deleting_upgrade_tests.rs"]
mod deleting_upgrade_tests;
