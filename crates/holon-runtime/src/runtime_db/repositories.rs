//! Domain repository implementations and their transaction helpers.

pub(crate) use holon_storage::workspace_context::{
    active_execution_roots_on, decode_execution_root_entry_payload, workspace_entries_on,
};

pub(crate) use holon_storage::codec::{enum_string, reserve_source_vec_slot, timestamp};
pub(crate) use holon_storage::codec::{parse_optional_timestamp, parse_timestamp};
pub(crate) use holon_storage::evidence::{
    context_anchor_messages_on, context_message_by_id_on, context_recent_transcript_on,
    context_transcript_by_id_on, context_transcript_for_turns_on, decode_message_payload,
    decode_transcript_entry_payload, latest_trusted_operator_on,
};
pub(crate) use holon_storage::external_trigger::{
    context_external_triggers_on, decode_external_trigger_payload,
};
pub(crate) use holon_storage::wait::{
    context_active_waits_on, decode_wait_condition_row, wait_condition_decode_error,
};

pub(crate) use holon_storage::task::upsert_task_tx;
#[cfg(any(test, feature = "http-test-support"))]
pub fn upsert_task_for_fixture(db: &super::RuntimeDb, record: &TaskRecord) -> Result<()> {
    db.transaction(|tx| upsert_task_tx(tx, record).map(|_| ()))
}

pub(crate) use holon_storage::task::{
    decode_task_payload, is_active_task_status, is_terminal_task_status,
    slim_task_record_for_payload, task_detail_i64, task_detail_string, task_revision,
    task_transition, truncate_task_payload_string, write_task_row_tx, write_task_row_with_mode_tx,
    StateTransitionOutcome, TaskRowWriteMode,
};

use holon_storage::work_item;
pub(crate) use holon_storage::work_item::{
    context_active_continuations_on, context_non_open_work_items_on, context_open_work_items_on,
    context_work_item_by_id_on, context_work_items_by_ids_on,
    decode_work_item_continuation_payload, decode_work_item_payload, insert_new_work_item_tx,
    update_expected_work_item_tx,
};

#[cfg(all(test, holon_lib_test_shard = "a"))]
pub(crate) use holon_storage::task::slim_task_detail_value;
#[cfg(test)]
pub(crate) use holon_storage::turn::validate_turn_record_identity;
pub(crate) use holon_storage::turn::{
    context_owner_turns_on, context_recent_turns_on, context_turn_by_id_on,
    decode_turn_record_payload,
};

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{anyhow, Context, Result};
use chrono::{DateTime, Utc};
use rusqlite::{params, params_from_iter, Connection, OptionalExtension, Transaction};
use sha2::{Digest, Sha256};

use crate::runtime_db::agent_relations::{
    canonical_relations_from_connection, transition_supervision_state_tx,
    upsert_canonical_record_set_tx,
};
use crate::runtime_db::context_inputs::{ContextDurableRead, ContextScopeFacts};
use crate::runtime_db::conversation::{
    assigned_turn_id_tx, bump_source_revision_tx, bump_turn_revision_tx, SOURCE_OPERATOR,
    SOURCE_WAIT,
};
use crate::runtime_db::evidence::*;
use crate::runtime_db::index_outbox::RuntimeIndexChange;
use crate::runtime_db::transitions::{
    apply_work_item_mutation_tx, execution_protocol_repository, inject_fault,
    trigger_wait_and_enqueue_tx, validate_work_item_mutation_tx, PostCommitEffects,
    WorkItemMutation,
};
use crate::runtime_db::types::*;
use crate::runtime_db::workspace_context::WorkspaceContextChange;
use crate::runtime_db::write_queue::RuntimeDbWriteContext;
use crate::runtime_db::RuntimeStateTransitionConflict;
use crate::runtime_event::RuntimeEventKind;
use crate::types::*;
pub(crate) use holon_storage::evidence::context_evidence_by_id_on;
pub(crate) use holon_storage::evidence::upsert_execution_root_entry_unchecked_tx;

const MESSAGES_APPEND: RuntimeDbWriteContext =
    RuntimeDbWriteContext::sync("messages.append", "messages");
const MESSAGES_UPSERT: RuntimeDbWriteContext =
    RuntimeDbWriteContext::sync("messages.upsert", "messages");
const TRANSCRIPTS_APPEND: RuntimeDbWriteContext =
    RuntimeDbWriteContext::sync("transcripts.append", "transcript_entries");
const TRANSCRIPTS_UPSERT: RuntimeDbWriteContext =
    RuntimeDbWriteContext::sync("transcripts.upsert", "transcript_entries");
const TURN_RECORDS_UPSERT: RuntimeDbWriteContext =
    RuntimeDbWriteContext::sync("turn_records.upsert", "turn_records");
const BRIEFS_APPEND: RuntimeDbWriteContext = RuntimeDbWriteContext::sync("briefs.append", "briefs");

#[cfg(holon_lib_test_shard = "b")]
#[cfg(test)]
#[path = "repositories/advisory_read_tests.rs"]
mod advisory_read_tests;

pub(in crate::runtime_db) fn clone_timer_body<T: Clone + serde::Serialize>(value: &T) -> Result<T> {
    Ok(value.clone())
}

pub(crate) use holon_storage::codec::borrowed_sql_text;

#[derive(Debug, Clone, serde::Serialize)]
pub(crate) enum AgentDeletionAdmission {
    ExpectedRevision(u64),
    SupervisingParent {
        parent_agent_id: String,
        expected_incarnation: u64,
        parent_incarnation: u64,
    },
    TerminalEphemeralChild {
        parent_agent_id: String,
        task_id: String,
    },
    /// Control-plane-authorized safe cleanup (#4770 rule 1): the same
    /// admission blockers, target shape, incarnation check, persistent job,
    /// and idempotency as a supervising parent, but authorization comes from
    /// control-plane authentication instead of a runtime-bound caller.
    ControlPlaneCleanup {
        expected_incarnation: u64,
    },
}

#[derive(Debug, Clone, serde::Serialize)]
pub(crate) struct AgentDeletionRequest {
    pub agent_id: String,
    pub admission: AgentDeletionAdmission,
    pub requested_by: String,
    pub cascade_supervised_children: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct LegacyDeletionScanBatch {
    pub identities: Vec<AgentIdentityRecord>,
    start_cursor: Option<String>,
    pub cursor: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("terminal child deletion admission rejected for agent {agent_id}: {reason}")]
pub(crate) struct TerminalChildDeletionAdmissionRejected {
    agent_id: String,
    reason: String,
}

impl TerminalChildDeletionAdmissionRejected {
    pub(crate) fn new(agent_id: &str, reason: impl Into<String>) -> Self {
        Self {
            agent_id: agent_id.to_string(),
            reason: reason.into(),
        }
    }
}

pub(crate) fn is_terminal_child_deletion_admission_rejected(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause
            .downcast_ref::<TerminalChildDeletionAdmissionRejected>()
            .is_some()
    })
}

impl WorkItemRepository<'_> {
    /// Fixture-only use of the original Work writer protocol. A raw insert
    /// deliberately cannot qualify a body for later domain readers.
    #[cfg(test)]
    pub(crate) fn insert_new_qualified_for_fixture(
        &self,
        record: &WorkItemRecord,
        identity_incarnation: u64,
    ) -> Result<bool> {
        use crate::runtime::resident_work::{WorkCaptureRequest, WorkFamily, WorkKey};
        self.db.transaction(|tx| {
            let scope = crate::runtime::resident_input_evidence::InputEvidenceScope {
                agent_id: record.agent_id.clone(),
                identity_incarnation,
            };
            let keys = BTreeSet::from([WorkKey::new(WorkFamily::Work, &record.id)]);
            let proof = super::work_snapshot::prepare_work_write_tx(tx, &scope, &keys)?;
            let inserted = insert_new_work_item_tx(tx, record)?;
            let state = super::context_inputs::ContextDurableRead::new(tx, &record.agent_id)
                .scope_facts()?
                .state
                .context("Work fixture requires State")?;
            super::work_snapshot::register_work_writes_tx(
                tx,
                &proof,
                &keys,
                &BTreeSet::new(),
                &state,
                &super::work_snapshot::WorkDomainLoadRequest {
                    capture: WorkCaptureRequest::current(),
                    record_limit: 4096,
                    byte_limit: 16 * 1024 * 1024,
                },
            )?;
            Ok(inserted)
        })
    }

    pub fn insert_new(&self, record: &WorkItemRecord) -> Result<bool> {
        self.db.transaction_with_context(
            RuntimeDbWriteContext::sync("work_items.insert_new", "work_items"),
            |tx| insert_new_work_item_tx(tx, record),
        )
    }

    pub fn insert_new_with_index_changes(
        &self,
        record: &WorkItemRecord,
        changes: &[RuntimeIndexChange],
    ) -> Result<bool> {
        let context = RuntimeDbWriteContext::sync("work_items.insert_new", "work_items");
        self.db.transaction_with_context(context, |tx| {
            let inserted = insert_new_work_item_tx(tx, record)?;
            if inserted {
                insert_runtime_index_changes_tx(tx, changes)?;
            }
            Ok(inserted)
        })
    }

    pub fn update_expected(&self, record: &WorkItemRecord, expected_revision: u64) -> Result<bool> {
        self.update_expected_with_index_changes(record, expected_revision, &[])
    }

    pub fn update_expected_with_index_changes(
        &self,
        record: &WorkItemRecord,
        expected_revision: u64,
        changes: &[RuntimeIndexChange],
    ) -> Result<bool> {
        // Offline writers cannot mutate an already-qualified Work body.
        // Live owners use the original Work transaction and acknowledge its facts.
        use crate::runtime_db::transitions::{
            ExecutionProtocolTransition, WorkItemMutation, WorkItemTransitionCommand,
        };
        let context = RuntimeDbWriteContext::sync("work_items.update_expected", "work_items");
        self.db.transaction_with_context(context, |tx| {
            super::work_snapshot::validate_unscoped_work_item_write_tx(tx, &record.id)?;
            Ok(self
                .db
                .transitions()
                .commit_work_item_tx(
                    tx,
                    &WorkItemTransitionCommand {
                        agent_id: record.agent_id.clone(),
                        mutation: WorkItemMutation::Update {
                            record: record.clone(),
                            expected_revision,
                        },
                        agent_state: None,
                        brief_evidence: Vec::new(),
                        audit_events: Vec::new(),
                        index_changes: changes.to_vec(),
                        notify_scheduler: false,
                        fault: None,
                    },
                    &ExecutionProtocolTransition::default(),
                    true,
                )?
                .applied)
        })
    }

    pub fn latest(&self, work_item_id: &str) -> Result<Option<WorkItemRecord>> {
        self.db
            .with_read(|connection| work_item::work_item_by_id_on(connection, work_item_id))
    }

    pub fn latest_for_agent(&self, agent_id: &str, limit: usize) -> Result<Vec<WorkItemRecord>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        self.db
            .with_read(|connection| work_item::latest_work_items_on(connection, agent_id, limit))
    }

    /// All open work items for one agent. Open items are scheduler candidates,
    /// so this set is naturally bounded by live scheduling state.
    pub fn open_for_agent(&self, agent_id: &str) -> Result<Vec<WorkItemRecord>> {
        self.db
            .with_read(|connection| context_open_work_items_on(connection, agent_id))
    }

    pub(crate) fn nonterminal_for_agent(&self, agent_id: &str) -> Result<Vec<WorkItemRecord>> {
        self.db
            .with_read(|connection| work_item::nonterminal_work_items_on(connection, agent_id))
    }

    /// Most recent non-open work items for one agent, bounded by `limit`.
    /// Projections only surface a small window of terminal history.
    pub fn latest_non_open_for_agent(
        &self,
        agent_id: &str,
        limit: usize,
    ) -> Result<Vec<WorkItemRecord>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        self.db
            .with_read(|connection| context_non_open_work_items_on(connection, agent_id, limit))
    }

    /// Batched lookup of work items by id, replacing per-id connections on
    /// projection paths. Ids without a row are silently absent.
    pub fn latest_many(&self, work_item_ids: &[String]) -> Result<Vec<WorkItemRecord>> {
        self.latest_many_by_id(work_item_ids)
    }

    pub(crate) fn latest_many_borrowed(
        &self,
        work_item_ids: &[&str],
    ) -> Result<Vec<WorkItemRecord>> {
        self.latest_many_by_id(work_item_ids)
    }

    fn latest_many_by_id(&self, work_item_ids: &[impl AsRef<str>]) -> Result<Vec<WorkItemRecord>> {
        let mut records = Vec::new();
        for chunk in work_item_ids.chunks(work_item::WORK_ITEM_ID_BATCH_SIZE) {
            self.db.with_read(|connection| {
                work_item::append_work_items_by_ids_on(connection, chunk, &mut records)
            })?;
        }
        Ok(records)
    }

    pub fn latest_all(&self) -> Result<Vec<WorkItemRecord>> {
        self.db
            .with_read(|connection| work_item::all_work_items_on(connection))
    }
}

// These obligations independently require discovery, including for retired
// or missing owners. Never restrict them to a current identity/incarnation.
const STARTUP_OBLIGATIONS: &str =
            "SELECT agent_id FROM agent_states
             UNION SELECT agent_id FROM queue_entries WHERE status IN ('queued', 'dequeued', 'interrupted', 'interjected')
             UNION SELECT agent_id FROM turn_records WHERE json_extract(payload_json, '$.terminal') IS NULL
             UNION SELECT agent_id FROM execution_protocol_attempts WHERE lifecycle_state = 'open'
             UNION SELECT agent_id FROM execution_protocol_work_items WHERE lifecycle_state != 'terminal'
             UNION SELECT agent_id FROM work_items WHERE state IN ('open', 'completing') OR EXISTS (SELECT 1 FROM json_each(work_items.payload_json, '$.work_refs') r WHERE json_extract(r.value, '$.status') = 'active')
             UNION SELECT agent_id FROM work_item_continuations WHERE state = 'active'
             UNION SELECT agent_id FROM task_result_settlements WHERE state != 'settled'
             UNION SELECT agent_id FROM wait_conditions WHERE status IN ('active', 'triggered')
             UNION SELECT owner_agent_id FROM tasks WHERE status IN ('queued', 'running', 'cancelling')
             UNION SELECT agent_id FROM timers WHERE status IN ('active', 'scheduled', 'paused')
             UNION SELECT t.agent_id FROM timer_wakes w JOIN timers t ON t.timer_id=w.timer_id WHERE w.status='pending'
             UNION SELECT target_agent_id FROM external_triggers WHERE status='active'";

impl AgentStateRepository<'_> {
    /// Full layout inventory for the file cutover guard, including orphan seeds.
    pub(crate) fn startup_mutation_agent_ids(&self) -> Result<Vec<String>> {
        let connection = self.db.connection()?;
        let mut statement = connection.prepare(&format!(
            "SELECT agent_id FROM agent_identities
             UNION SELECT agent_id FROM episode_continuity_seeds
             UNION SELECT agent_id FROM dispatch_memory_checkpoints WHERE state != 'done'
             UNION {STARTUP_OBLIGATIONS} ORDER BY 1"
        ))?;
        let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Only subtract finalized tombstones from the identity/seed inventory.
    /// Use durable projections, not JSON scans of identity or deletion history.
    /// A disposition covers exactly one original checkpoint, not its siblings.
    pub(crate) fn startup_recovery_agent_ids(&self) -> Result<Vec<String>> {
        use holon_storage::migrations::STARTUP_TOMBSTONE_EXCEPTIONS;

        let mut connection = self.db.connection()?;
        let tx = connection.transaction()?;
        let mut statement = tx.prepare(&format!(
            "WITH candidates(agent_id) AS MATERIALIZED (
             SELECT agent_id FROM agent_identities
             UNION SELECT agent_id FROM episode_continuity_seeds
             EXCEPT SELECT i.agent_id FROM agent_identities i
               JOIN agent_identity_reservations r USING(agent_id)
               JOIN agent_deletion_jobs j USING(agent_id)
               WHERE i.status='deleted' AND i.archived_at IS NOT NULL
                 AND r.reservation_state='retired' AND r.retired_at IS NOT NULL
                 AND j.status='completed' AND j.phase='finalize' AND j.completed_at IS NOT NULL
             UNION {STARTUP_TOMBSTONE_EXCEPTIONS}
             UNION SELECT agent_id FROM turn_records WHERE terminal_kind IS NULL
             UNION SELECT c.agent_id FROM dispatch_memory_checkpoints c
               WHERE c.state != 'done' AND NOT EXISTS (
                 SELECT 1 FROM dispatch_memory_retired_handoffs h
                 JOIN agent_identities i ON i.agent_id=h.agent_id
                 WHERE h.agent_id=c.agent_id AND h.identity_incarnation=c.identity_incarnation
                   AND h.turn_id=c.turn_id AND h.source_message_id=c.source_message_id
                   AND h.turn_index=c.turn_index AND h.seed_digest=c.seed_digest
                   AND h.checkpoint_digest=c.record_digest)
             UNION {STARTUP_OBLIGATIONS})
             SELECT agent_id,NULL,NULL,NULL,NULL,NULL FROM candidates
             UNION ALL
             SELECT h.agent_id,h.identity_incarnation,h.run_id,h.runtime_lease_id,
                    json_extract(h.payload_json,'$.physical_stop.owner_epoch'),h.source_message_id
             FROM dispatch_memory_retired_handoffs h
             JOIN dispatch_memory_checkpoints c USING(agent_id,identity_incarnation,turn_id)
             WHERE c.state != 'done'
               AND NOT EXISTS (SELECT 1 FROM candidates a WHERE a.agent_id=h.agent_id)
             ORDER BY 1"
        ))?;
        let mut candidates = Vec::new();
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            let agent_id: String = row.get(0)?;
            let Some(identity_incarnation) = row.get(1)? else {
                candidates.push(agent_id);
                continue;
            };
            // A filtered owner bypasses the Host's physical disposition check.
            // Require the same proof in this snapshot before excluding it.
            let scope = crate::runtime::resident_input_evidence::InputEvidenceScope {
                agent_id,
                identity_incarnation,
            };
            anyhow::ensure!(
                super::dispatch_memory::retired_physical_handoff_exists_tx(
                    &tx,
                    &scope,
                    &row.get::<_, String>(2)?,
                    &row.get::<_, String>(3)?,
                    row.get(4)?,
                    &row.get::<_, String>(5)?,
                )?,
                "retired startup disposition disappeared"
            );
        }
        Ok(candidates)
    }

    /// The Host reserves all startup scopes and excludes loaded/draining
    /// runtimes. Stale waits and Stopped timer/queue/state cleanup share one ACK.
    #[cfg(test)]
    pub(crate) fn reconcile_stale_waits_at_startup(
        &self,
        fault: Option<crate::runtime_db::transitions::TransitionFaultPoint>,
    ) -> Result<(usize, BTreeMap<String, AgentState>)> {
        self.reconcile_stale_waits_at_startup_inner(None, None, fault)
            .map(|(n, states, _)| (n, states))
    }

    #[cfg(test)]
    pub(crate) fn reconcile_stale_waits_at_startup_in_scopes(
        &self,
        scopes: &[crate::runtime_db::transitions::StartupInputRecoveryScope],
        admission: &super::input_evidence_snapshot::legacy_recovery::ExclusiveStartupInputRecovery<
            '_,
        >,
        request: &super::work_snapshot::WorkDomainLoadRequest,
        fault: Option<crate::runtime_db::transitions::TransitionFaultPoint>,
    ) -> Result<(usize, BTreeMap<String, AgentState>)> {
        admission.validate_database(self.db)?;
        self.reconcile_stale_waits_at_startup_inner(Some((scopes, admission, request)), None, fault)
            .map(|(n, states, _)| (n, states))
    }

    pub(crate) fn reconcile_stale_waits_at_startup_with_scheduling(
        &self,
        scopes: &[crate::runtime_db::transitions::StartupInputRecoveryScope],
        admission: &super::input_evidence_snapshot::legacy_recovery::ExclusiveStartupInputRecovery<
            '_,
        >,
        work_request: &super::work_snapshot::WorkDomainLoadRequest,
        scheduling_request: &super::scheduling_snapshot::SchedulingDomainLoadRequest,
        accounting: &[crate::runtime::resident_input_evidence::InputEvidenceScope],
        ledger: &crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger,
        fault: Option<crate::runtime_db::transitions::TransitionFaultPoint>,
    ) -> Result<(
        usize,
        BTreeMap<String, AgentState>,
        super::scheduling_snapshot::StartupSchedulingAck,
    )> {
        admission.validate_database(self.db)?;
        let (count, states, ack) = self.reconcile_stale_waits_at_startup_inner(
            Some((scopes, admission, work_request)),
            Some((scheduling_request, accounting, ledger)),
            fault,
        )?;
        Ok((
            count,
            states,
            ack.context("startup Scheduling ACK missing")?,
        ))
    }

    fn reconcile_stale_waits_at_startup_inner(
        &self,
        preparation: Option<(
            &[crate::runtime_db::transitions::StartupInputRecoveryScope],
            &super::input_evidence_snapshot::legacy_recovery::ExclusiveStartupInputRecovery<'_>,
            &super::work_snapshot::WorkDomainLoadRequest,
        )>,
        scheduling: Option<(
            &super::scheduling_snapshot::SchedulingDomainLoadRequest,
            &[crate::runtime::resident_input_evidence::InputEvidenceScope],
            &crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger,
        )>,
        fault: Option<crate::runtime_db::transitions::TransitionFaultPoint>,
    ) -> Result<(
        usize,
        BTreeMap<String, AgentState>,
        Option<super::scheduling_snapshot::StartupSchedulingAck>,
    )> {
        use super::work_snapshot;
        use crate::runtime::resident_input_evidence::InputEvidenceScope;
        use crate::runtime_db::transitions::{StartupInputRecoveryScope, TransitionFaultPoint};

        let context = RuntimeDbWriteContext::sync(
            "agent_states.reconcile_stale_waits_at_startup",
            "agent_states",
        );
        self.db.transaction_with_context(context, |tx| {
            let scheduling_material=if let Some((request,accounting,ledger))=scheduling {
                let (scopes,admission,_)=preparation.context("Scheduling startup lacks original exclusive actor")?;
                Some(super::scheduling_snapshot::StartupSchedulingMaterial::prepare_tx(tx,scopes,accounting,request,ledger,admission)?)
            }else{None};
            let mut states = {
                let mut statement = tx.prepare("SELECT payload_json FROM agent_states")?;
                let records = statement
                    .query_map([], |row| row.get::<_, String>(0))?
                    .map(|row| decode_agent_state_payload(&row?))
                    .collect::<Result<Vec<_>>>()?;
                records.into_iter().map(|state| (state.id.clone(), state)).collect::<BTreeMap<_, _>>()
            };
            let waits = {
                let mut statement = tx.prepare(
                    "SELECT wait_condition_id, agent_id, work_item_id, status, kind, source,
                        subject_ref, waiting_for, created_at, updated_at, expires_at,
                        resolved_at, cancelled_at, last_turn_id, trigger_message_id, triggered_at,
                        wake_sources_json, continuation_json
                     FROM wait_conditions WHERE status IN ('active', 'triggered')",
                )?;
                let records = statement.query_map([], |row| {
                    decode_wait_condition_row(row).map_err(wait_condition_decode_error)
                })?.collect::<std::result::Result<Vec<_>, _>>()?;
                records
            };
            let tasks = {
                let mut statement = tx.prepare(if scheduling.is_some(){super::scheduling_snapshot::startup_maintenance::WAIT_TASK_POOL}else{"SELECT payload_json FROM tasks"})?;
                let records = statement.query_map([], |row| row.get::<_, String>(0))?
                    .map(|row| decode_task_payload(&row?)).collect::<Result<Vec<_>>>()?;
                records
            };
            let external_triggers = {
                let mut statement = tx.prepare(if scheduling.is_some(){super::scheduling_snapshot::startup_maintenance::WAIT_TRIGGER_POOL}else{"SELECT payload_json FROM external_triggers"})?;
                let records = statement.query_map([], |row| row.get::<_, String>(0))?
                    .map(|row| decode_external_trigger_payload(&row?)).collect::<Result<Vec<_>>>()?;
                records
            };
            let timers = {
                let mut statement = tx.prepare(if scheduling.is_some(){super::scheduling_snapshot::startup_maintenance::WAIT_TIMER_POOL}else{"SELECT payload_json FROM timers"})?;
                let records = statement.query_map([], |row| row.get::<_, String>(0))?
                    .map(|row| decode_timer_payload(&row?)).collect::<Result<Vec<_>>>()?;
                records
            };
            let mut task_status = BTreeMap::new();
            for task in &tasks {
                task_status.entry((task.agent_id.as_str(), task.id.as_str())).or_insert(&task.status);
            }
            let active_triggers = external_triggers.iter()
                .filter(|trigger| trigger.status == ExternalTriggerStatus::Active)
                .map(|trigger| (trigger.target_agent_id.as_str(), trigger.external_trigger_id.as_str()))
                .collect::<BTreeSet<_>>();
            let live_timers = timers.iter()
                .filter(|timer| timer.status.is_live())
                .map(|timer| (timer.agent_id.as_str(), timer.id.as_str()))
                .collect::<BTreeSet<_>>();
            let mut stale_waits = Vec::new();
            for wait in waits {
                let owner = wait.agent_id.as_str();
                let stopped = states.get(&wait.agent_id)
                    .is_some_and(|state| state.status == AgentStatus::Stopped);
                let task_stale = wait.wake_sources.iter().any(|source| {
                    let WakeSource::TaskResult { task_id } = source else { return false; };
                    task_status.get(&(owner, task_id.as_str()))
                        .is_none_or(|status| matches!(status,
                            TaskStatus::Completed | TaskStatus::Failed | TaskStatus::Cancelled | TaskStatus::Interrupted))
                });
                let external_stale = wait.wake_sources.iter().any(|source| {
                    let WakeSource::ExternalIngress { external_trigger_id } = source else { return false; };
                    external_trigger_id.as_ref().is_none_or(|trigger_id| {
                        !active_triggers.contains(&(owner, trigger_id.as_str()))
                    })
                });
                let timer_stale = wait.kind == WaitConditionKind::Timer
                    && wait.subject_ref.as_ref().is_none_or(|timer_id| {
                        !live_timers.contains(&(owner, timer_id.as_str()))
                    });
                let wait_recheck_survives_stop =
                    wait.work_item_id.is_none() && wait.recheck_at().is_some();
                if (stopped && !wait_recheck_survives_stop) || task_stale || external_stale || timer_stale {
                    stale_waits.push(wait);
                }
            }
            let mut prepared_bound = BTreeMap::new();
            if let Some((scopes, _admission, request)) = preparation {
                let candidate_ids = stale_waits.iter().fold(BTreeMap::<String,BTreeSet<String>>::new(),|mut ids,wait| {
                    ids.entry(wait.agent_id.clone()).or_default().insert(wait.id.clone());ids
                });
                let mut agents=BTreeSet::new();
                for authority in scopes {
                    let agent=authority.agent_id();
                    anyhow::ensure!(agents.insert(agent.to_owned()),"duplicate startup Wait scope");
                    let ids=candidate_ids.get(agent).cloned().unwrap_or_default();
                    match authority {
                        StartupInputRecoveryScope::Current(scope)=>{
                            super::input_evidence_writes::validate_input_evidence_scope_tx(tx,scope,agent)?;
                            if !ids.is_empty() {
                                prepared_bound.insert(
                                    agent.to_owned(),
                                    work_snapshot::prepare_existing_work_wait_cleanup_tx(
                                        tx,
                                        scope,
                                        &ids,
                                        request,
                                        crate::runtime::versioned_domain::ScopeLiveness::ActiveOnly,
                                    )?,
                                );
                            }
                        }
                        StartupInputRecoveryScope::Retired{identity_incarnation,status,..}=>{
                            anyhow::ensure!(*identity_incarnation>0 && *status!=crate::types::AgentRegistryStatus::Active,"invalid retired startup Wait scope");
                            let (normalized,payload):(String,String)=tx.query_row("SELECT status,payload_json FROM agent_identities WHERE agent_id=?1",[agent],|r|Ok((r.get(0)?,r.get(1)?)))?;
                            let identity=decode_agent_identity_payload(&payload)?;
                            anyhow::ensure!(identity.agent_id==agent && identity.incarnation==*identity_incarnation && identity.status==*status
                                && serde_json::to_value(&identity.status)?.as_str()==Some(normalized.as_str()),"retired startup Wait identity changed");
                            if *status == crate::types::AgentRegistryStatus::Deleting && !ids.is_empty() {
                                let scope=InputEvidenceScope{agent_id:agent.into(),identity_incarnation:*identity_incarnation};
                                prepared_bound.insert(
                                    agent.to_owned(),
                                    work_snapshot::prepare_existing_work_wait_cleanup_tx(
                                        tx,
                                        &scope,
                                        &ids,
                                        request,
                                        crate::runtime::versioned_domain::ScopeLiveness::ActiveOrDeletingRecovery,
                                    )?,
                                );
                            }
                        }
                    }
                }
                anyhow::ensure!(candidate_ids.keys().all(|agent|agents.contains(agent))
                    && states.values().filter(|state|state.status==AgentStatus::Stopped).all(|state|agents.contains(&state.id)),
                    "startup Wait cleanup has an unreserved write scope");
            }
            let scheduling_cleanup=if let Some(material)=scheduling_material {
                let (scopes,admission,_)=preparation.context("Scheduling startup preparation missing")?;
                let (_,_,ledger)=scheduling.context("Scheduling startup ledger missing")?;
                Some(material.prepare_stopped_tx(tx,&states,scopes,ledger,admission)?)
            }else{None};
            inject_fault(fault, TransitionFaultPoint::AfterValidation)?;
            let now = Utc::now();
            let cancelled=stale_waits.len();
            let mut actual=BTreeMap::<String,WaitConditionWrites>::new();
            for mut wait in stale_waits {
                wait.status=WaitConditionStatus::Cancelled;
                wait.updated_at=now;
                wait.cancelled_at=Some(now);
                let writes=upsert_wait_condition_with_writes_tx(tx,&wait)?;
                actual.entry(wait.agent_id.clone()).or_default().extend(writes)?;
            }
            let mut scheduling_actual=BTreeMap::new();
            for state in states.values().filter(|state| state.status == AgentStatus::Stopped) {
                let writes=cancel_active_timers_with_writes_tx(tx,&state.id,now)?;
                scheduling_actual.insert(state.id.clone(),writes);
                let pending = {
                    let mut statement = tx.prepare(
                        "SELECT payload_json FROM queue_entries WHERE agent_id = ?1 AND status IN ('queued', 'interrupted')",
                    )?;
                    let records = statement.query_map([&state.id], |row| row.get::<_, String>(0))?
                        .map(|row| decode_queue_entry_payload(&row?)).collect::<Result<Vec<_>>>()?;
                    records
                };
                for mut entry in pending {
                    entry.status = QueueEntryStatus::Aborted;
                    entry.updated_at = now;
                    upsert_queue_entry_tx(tx, &entry)?;
                }
            }
            for state in states.values_mut() {
                state.pending = super::current_query::pending_queue_count(tx, &state.id)?;
            }
            inject_fault(fault, TransitionFaultPoint::AfterCanonicalWrites)?;
            if let Some((_, _, request)) = preparation {
                for (agent, proof) in &prepared_bound {
                    if let Some(writes) = actual.get(agent) {
                        // Host is preactivation. Preserve exact qualification in
                        // this ACK; its next bootstrap builds the resident root.
                        work_snapshot::register_existing_work_wait_cleanup_tx(tx,proof,writes,states.get(agent),request)?;
                    }
                }
            }
            let scheduling_ack=if let Some(cleanup)=scheduling_cleanup {
                let (_,admission,_)=preparation.context("Scheduling startup original actor missing")?;
                let (_,_,ledger)=scheduling.context("Scheduling startup ledger missing")?;
                Some(cleanup.finish_tx(tx,&scheduling_actual,ledger,admission)?)
            }else{None};
            inject_fault(fault, TransitionFaultPoint::BeforeCommit)?;
            Ok((cancelled, states,scheduling_ack))
        })
    }

    /// Fixture setup only: bypasses live runtime mutation ownership.
    #[doc(hidden)]
    pub fn upsert_for_fixture(&self, record: &AgentState) -> Result<()> {
        self.db.transaction(|tx| {
            holon_storage::agent_state::upsert_agent_state_unchecked_at_tx(
                tx,
                record,
                Utc::now(),
                |_| Ok(()),
                |_| Ok(()),
            )
        })
    }

    /// Fixture setup only: initializes a fresh cold scope, never updates live State.
    #[doc(hidden)]
    pub fn initialize_cold_for_fixture(
        &self,
        record: &AgentState,
        identity_incarnation: u64,
    ) -> Result<()> {
        use super::scheduling_snapshot::{
            prepare_scheduling_domain_snapshot_tx, SchedulingDomainLoadRequest,
        };
        use crate::runtime::{
            input_evidence_budget::InputEvidenceBudgetLedger,
            resident_input_evidence::InputEvidenceScope,
            resident_scheduling::SchedulingCaptureRequest,
        };

        let ledger = InputEvidenceBudgetLedger::new(crate::config::StateMemoryLimits::default())?;
        let limits = ledger.limits();
        let request = SchedulingDomainLoadRequest {
            capture: SchedulingCaptureRequest::current(),
            record_limit: usize::try_from(limits.record_limit)?,
            byte_limit: usize::try_from(
                limits
                    .history_per_agent_bytes
                    .checked_add(limits.pending_per_agent_bytes)
                    .context("fixture Scheduling byte limit overflow")?,
            )?,
        };
        let scope = InputEvidenceScope {
            agent_id: record.id.clone(),
            identity_incarnation,
        };
        self.db.transaction(|tx| {
            let raw: Option<String> = tx
                .query_row(
                    "SELECT payload_json FROM agent_identities WHERE agent_id=?1",
                    [&record.id],
                    |row| row.get(0),
                )
                .optional()?;
            let identity = decode_agent_identity_payload(
                &raw.context("cold fixture requires an existing active identity")?,
            )?;
            anyhow::ensure!(
                identity.agent_id == record.id
                    && identity.incarnation == identity_incarnation
                    && identity_incarnation > 0
                    && identity.status == crate::types::AgentRegistryStatus::Active,
                "cold fixture identity/incarnation is not active"
            );
            let exists: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM agent_states WHERE agent_id=?1)
                 OR EXISTS(SELECT 1 FROM scheduling_domain_current WHERE agent_id=?1)
                 OR EXISTS(SELECT 1 FROM scheduling_prune_tombstones WHERE agent_id=?1)
                 OR EXISTS(SELECT 1 FROM episode_continuity_seeds WHERE agent_id=?1)
                 OR EXISTS(SELECT 1 FROM timers WHERE agent_id=?1)
                 OR EXISTS(SELECT 1 FROM external_triggers WHERE target_agent_id=?1)",
                [&record.id],
                |row| row.get(0),
            )?;
            anyhow::ensure!(
                !exists,
                "cold fixture scope already has State/Scheduling material"
            );
            upsert_agent_state_tx(tx, record)?;
            prepare_scheduling_domain_snapshot_tx(tx, &scope, &request, &ledger)?
                .require_current()?;
            Ok(())
        })
    }

    pub fn latest(&self, agent_id: &str) -> Result<Option<AgentState>> {
        self.db
            .with_read(|connection| projected_agent_state_on(connection, agent_id))
    }

    pub(crate) fn latest_for_incarnation(
        &self,
        agent_id: &str,
        incarnation: u64,
    ) -> Result<Option<AgentState>> {
        self.db.with_read(|connection| {
            let tx = connection.transaction()?;
            let identity =
                super::context_inputs::ContextDurableRead::new(&tx, agent_id).identity_fact()?;
            let state = match identity {
                Some(identity)
                    if identity.status == AgentRegistryStatus::Active
                        && identity.incarnation == incarnation =>
                {
                    projected_agent_state_on(&tx, agent_id)?
                }
                _ => None,
            };
            tx.commit()?;
            Ok(state)
        })
    }

    pub fn latest_all(&self) -> Result<Vec<AgentState>> {
        self.db.with_read(|connection| {
            let mut statement = connection.prepare(
                "SELECT s.payload_json,
                   (SELECT COUNT(*) FROM queue_entries q
                    WHERE q.agent_id=s.agent_id AND q.status IN ('queued','interrupted'))
                 FROM agent_states s",
            )?;
            let mut rows = statement.query([])?;
            let mut states = Vec::new();
            while let Some(row) = rows.next()? {
                let payload = borrowed_sql_text(row, 0)?;
                states.push(decode_agent_state_projection(payload, row.get(1)?)?);
            }
            Ok(states)
        })
    }
}

impl WorkspaceEntryRepository<'_> {
    pub(crate) fn get(&self, workspace_id: &str) -> Result<Option<WorkspaceEntry>> {
        self.db.with_read(|connection| {
            let payload: Option<String> = connection
                .query_row(
                    "SELECT payload_json FROM workspace_entries WHERE workspace_id = ?1",
                    [workspace_id],
                    |row| row.get(0),
                )
                .optional()?;
            payload
                .as_deref()
                .map(holon_storage::workspace_context::decode_workspace_entry_payload)
                .transpose()
        })
    }

    pub fn upsert(&self, record: &WorkspaceEntry) -> Result<()> {
        self.db.write_workspace_context(|tx, ready| {
            let changed = upsert_workspace_entry_tx(tx, record)?;
            let change = (ready && changed).then(|| WorkspaceContextChange::Entry(record.clone()));
            Ok(((), change))
        })
    }

    pub fn latest_all(&self) -> Result<Vec<WorkspaceEntry>> {
        self.db
            .with_read(|connection| workspace_entries_on(&connection))
    }

    #[cfg(all(test, any(holon_lib_test_shard = "b", holon_lib_test_shard = "core-b")))]
    pub(crate) fn latest_all_for_preparation(&self) -> Result<Vec<WorkspaceEntry>> {
        self.db.read_for_preparation(|tx| workspace_entries_on(tx))
    }
}

impl WorkspaceOccupancyRepository<'_> {
    pub fn upsert(&self, record: &WorkspaceOccupancyRecord) -> Result<()> {
        self.db
            .transaction(|tx| upsert_workspace_occupancy_tx(tx, record))
    }

    pub fn latest_all(&self) -> Result<Vec<WorkspaceOccupancyRecord>> {
        self.db.with_read(|connection| {
            let mut statement = connection.prepare(
                "SELECT payload_json
             FROM workspace_occupancies
             ORDER BY acquired_at DESC, occupancy_id ASC",
            )?;
            let mut rows = statement.query([])?;
            let mut records = Vec::new();
            while let Some(row) = rows.next()? {
                let payload = borrowed_sql_text(row, 0)?;
                reserve_source_vec_slot(&mut records)?;
                records.push(decode_workspace_occupancy_payload(payload)?);
            }
            records.reverse();
            Ok(records)
        })
    }
}

#[derive(Clone, Copy)]
pub(crate) enum WorktreeCleanupTask<'a> {
    Completion {
        task_id: &'a str,
        owner: &'a str,
    },
    OriginalStop {
        record: &'a super::task_stop::TaskStopRecord,
        exit: &'a crate::host::TaskStopWorktreeProducerExit,
    },
}

impl<'a> WorktreeCleanupTask<'a> {
    fn key(self) -> (&'a str, &'a str) {
        match self {
            Self::Completion { task_id, owner } => (task_id, owner),
            Self::OriginalStop { record, .. } => (
                &record.intent.task.key.id,
                &record.intent.task.scope.agent_id,
            ),
        }
    }

    pub(crate) fn real_reference_allowance(
        self,
        root: &'a ExecutionRootEntry,
        allow_child_projection_before_detach: Option<
            crate::runtime::workspace::WorktreeCleanupChildDetach<'a>,
        >,
    ) -> crate::runtime::workspace::WorktreeCleanupAllowance<'a> {
        let expected_generation_token = root
            .worktree
            .as_ref()
            .and_then(|w| w.generation.as_ref())
            .map(|g| g.token.as_str());
        match self {
            Self::Completion { task_id, owner } => {
                crate::runtime::workspace::WorktreeCleanupAllowance::FinishingTask {
                    task_id,
                    owner_agent_id: owner,
                    owner_incarnation: None,
                    expected_generation_token,
                    allow_child_projection_before_detach,
                    drained_aborted_child: None,
                }
            }
            Self::OriginalStop { record, .. } => {
                crate::runtime::workspace::WorktreeCleanupAllowance::FinishingTask {
                    task_id: &record.intent.task.key.id,
                    owner_agent_id: &record.intent.task.scope.agent_id,
                    owner_incarnation: Some(record.intent.task.scope.identity_incarnation),
                    expected_generation_token,
                    allow_child_projection_before_detach,
                    drained_aborted_child: record.intent.child.as_ref().map(|child| {
                        (
                            child.scope.agent_id.as_str(),
                            child.scope.identity_incarnation,
                        )
                    }),
                }
            }
        }
    }
}

impl ExecutionRootEntryRepository<'_> {
    pub fn upsert(&self, record: &ExecutionRootEntry) -> Result<()> {
        self.db.write_workspace_context(|tx, ready| {
            let previous = upsert_execution_root_entry_tx(tx, record)?;
            let change = ready
                .then(|| {
                    WorkspaceContextChange::roots(tx, &record.workspace_id, previous.as_deref())
                })
                .transpose()?;
            Ok(((), change))
        })
    }

    /// A fresh explicit request supersedes any interrupted attempt. Its
    /// nonce cannot satisfy the generation check for historical cleanup.
    pub(crate) fn begin_explicit_worktree_removal_with_real_references(
        &self,
        expected: &ExecutionRootEntry,
        live_executions: &[crate::runtime::workspace::WorkspaceExecutionObservation],
        allowance: crate::runtime::workspace::WorktreeCleanupAllowance<'_>,
    ) -> Result<ExecutionRootEntry> {
        self.db.write_workspace_context(|tx, ready| {
            crate::runtime::workspace::check_worktree_real_references_on(
                tx,
                expected,
                live_executions,
                allowance,
            )?;
            let mut record = expected.clone();
            record
                .worktree
                .as_mut()
                .context("missing worktree metadata")?
                .removal_intent = Some(format!("explicit:{}", uuid::Uuid::new_v4()));
            let previous = upsert_execution_root_entry_tx(tx, &record)?;
            let change = ready
                .then(|| {
                    WorkspaceContextChange::roots(tx, &record.workspace_id, previous.as_deref())
                })
                .transpose()?;
            Ok((record, change))
        })
    }

    /// Begin removal using `#5840`'s shared real-reference check (no reliance
    /// on legacy `workspace_occupancies`).
    pub(crate) fn begin_worktree_removal_with_task_real_references(
        &self,
        expected: &ExecutionRootEntry,
        deletion_job: bool,
        finishing_task: Option<WorktreeCleanupTask<'_>>,
        live_executions: &[crate::runtime::workspace::WorkspaceExecutionObservation],
    ) -> Result<ExecutionRootEntry> {
        self.db.write_workspace_context(|tx, ready| {
            Self::require_task_cleanup_authority(tx, expected, finishing_task)?;
            let allowance = finishing_task.map_or(
                crate::runtime::workspace::WorktreeCleanupAllowance::None,
                |task| task.real_reference_allowance(expected, None),
            );
            crate::runtime::workspace::check_worktree_real_references_on(
                tx,
                expected,
                live_executions,
                allowance,
            )?;
            let mut record = expected.clone();
            let worktree = record
                .worktree
                .as_mut()
                .context("missing worktree metadata")?;
            let token = &worktree
                .generation
                .as_ref()
                .context("unknown worktree generation")?
                .token;
            match worktree.removal_intent.as_ref() {
                Some(intent) => {
                    anyhow::ensure!(intent == token, "removal intent generation mismatch");
                    return Ok((record, None));
                }
                None => worktree.removal_intent = Some(token.clone()),
            }
            let previous = if deletion_job {
                upsert_execution_root_entry_unchecked_tx(tx, &record)?
            } else {
                upsert_execution_root_entry_tx(tx, &record)?
            };
            let change = ready
                .then(|| {
                    WorkspaceContextChange::roots(tx, &record.workspace_id, previous.as_deref())
                })
                .transpose()?;
            Ok((record, change))
        })
    }

    /// Begin removal only for the exact registration that was inspected.
    /// The deletion job may bypass its own admission fence, but not the
    /// expected registration or live-reference checks.
    pub(crate) fn begin_worktree_removal_with_task(
        &self,
        expected: &ExecutionRootEntry,
        deletion_job: bool,
        finishing_task: Option<WorktreeCleanupTask<'_>>,
    ) -> Result<ExecutionRootEntry> {
        self.db.write_workspace_context(|tx, ready| {
            Self::require_task_cleanup_authority(tx, expected, finishing_task)?;
            Self::require_retirable_on(tx, expected, finishing_task.map(WorktreeCleanupTask::key))?;
            let mut record = expected.clone();
            let worktree = record
                .worktree
                .as_mut()
                .context("missing worktree metadata")?;
            let token = &worktree
                .generation
                .as_ref()
                .context("unknown worktree generation")?
                .token;
            match worktree.removal_intent.as_ref() {
                Some(intent) => {
                    anyhow::ensure!(intent == token, "removal intent generation mismatch");
                    return Ok((record, None));
                }
                None => worktree.removal_intent = Some(token.clone()),
            }
            let previous = if deletion_job {
                upsert_execution_root_entry_unchecked_tx(tx, &record)?
            } else {
                upsert_execution_root_entry_tx(tx, &record)?
            };
            let change = ready
                .then(|| {
                    WorkspaceContextChange::roots(tx, &record.workspace_id, previous.as_deref())
                })
                .transpose()?;
            Ok((record, change))
        })
    }

    pub(crate) fn check_worktree_retirable(&self, expected: &ExecutionRootEntry) -> Result<()> {
        self.db
            .with_read(|connection| Self::require_retirable_on(&connection, expected, None))
    }

    pub(crate) fn check_worktree_real_references(
        &self,
        expected: &ExecutionRootEntry,
        live_executions: &[crate::runtime::workspace::WorkspaceExecutionObservation],
        allowance: crate::runtime::workspace::WorktreeCleanupAllowance<'_>,
    ) -> Result<()> {
        self.db.with_read(|connection| {
            crate::runtime::workspace::check_worktree_real_references_on(
                &connection,
                expected,
                live_executions,
                allowance,
            )?;
            Ok(())
        })
    }

    pub(crate) fn handoff_original_stop_real_references(
        &self,
        root: &ExecutionRootEntry,
        record: &super::task_stop::TaskStopRecord,
        exit: &crate::host::TaskStopWorktreeProducerExit,
        live_executions: &[crate::runtime::workspace::WorkspaceExecutionObservation],
    ) -> Result<()> {
        let task = WorktreeCleanupTask::OriginalStop { record, exit };
        self.db.transaction(|tx| {
            super::task_stop::detach_original_stop_projection_tx(
                tx,
                record,
                exit,
                root,
                |tx, allow_child| {
                    crate::runtime::workspace::check_worktree_real_references_on(
                        tx,
                        root,
                        live_executions,
                        task.real_reference_allowance(root, allow_child),
                    )?;
                    Ok(())
                },
            )
        })
    }

    pub(crate) fn archive_worktree_if_current_with_real_references(
        &self,
        expected: &ExecutionRootEntry,
        finishing_task: Option<WorktreeCleanupTask<'_>>,
        live_executions: &[crate::runtime::workspace::WorkspaceExecutionObservation],
        explicit_allowance: Option<crate::runtime::workspace::WorktreeCleanupAllowance<'_>>,
    ) -> Result<()> {
        self.db.write_workspace_context(|tx, ready| {
            Self::require_task_cleanup_authority(tx, expected, finishing_task)?;
            let allowance = explicit_allowance.unwrap_or_else(|| {
                finishing_task.map_or(
                    crate::runtime::workspace::WorktreeCleanupAllowance::None,
                    |task| task.real_reference_allowance(expected, None),
                )
            });
            crate::runtime::workspace::check_worktree_real_references_on(
                tx,
                expected,
                live_executions,
                allowance,
            )?;
            let mut archived = expected.clone();
            archived.removed_at = Some(Utc::now());
            let previous = upsert_execution_root_entry_tx(tx, &archived)?;
            let change = ready
                .then(|| {
                    WorkspaceContextChange::roots(tx, &archived.workspace_id, previous.as_deref())
                })
                .transpose()?;
            Ok(((), change))
        })
    }

    fn require_task_cleanup_authority(
        tx: &Transaction<'_>,
        expected: &ExecutionRootEntry,
        finishing_task: Option<WorktreeCleanupTask<'_>>,
    ) -> Result<()> {
        match finishing_task {
            Some(WorktreeCleanupTask::Completion { task_id, owner }) => {
                anyhow::ensure!(
                    !original_task_deletion_fenced_on(tx, owner, task_id)?,
                    "task worktree cleanup authority changed"
                );
            }
            Some(WorktreeCleanupTask::OriginalStop { record, exit }) => {
                super::task_stop::require_original_stop_worktree_cleanup_tx(
                    tx, record, exit, expected,
                )?;
            }
            None => {}
        }
        Ok(())
    }

    pub(super) fn require_retirable_on(
        connection: &Connection,
        expected: &ExecutionRootEntry,
        finishing_key: Option<(&str, &str)>,
    ) -> Result<()> {
        let current = Self::get_on(connection, &expected.execution_root_id)?;
        anyhow::ensure!(
            current.as_ref() == Some(expected) && expected.removed_at.is_none(),
            "execution root registration changed during cleanup"
        );
        anyhow::ensure!(
            !Self::has_live_worktree_references_on(
                connection,
                expected,
                finishing_key,
                false,
                None
            )?,
            "execution root still has a live projection or task"
        );
        Ok(())
    }

    /// Only the exact registered artifact of the proven finishing task is
    /// exempt. Reconciliation checks occupancies separately for release proof.
    pub(super) fn has_live_worktree_references_on(
        connection: &Connection,
        root: &ExecutionRootEntry,
        finishing_key: Option<(&str, &str)>,
        include_occupancies: bool,
        holder: Option<&str>,
    ) -> Result<bool> {
        let generation = root
            .worktree
            .as_ref()
            .and_then(|artifact| artifact.generation.as_ref());
        Ok(connection.query_row(
            "SELECT (?6 AND EXISTS(SELECT 1 FROM workspace_occupancies
                 WHERE execution_root_id = ?1 AND released_at IS NULL
                   AND (?7 IS NULL OR holder_agent_id = ?7)))
              OR EXISTS(SELECT 1 FROM agent_states
                 WHERE (?7 IS NULL OR agent_id = ?7)
                   AND (json_extract(payload_json, '$.active_workspace_entry.execution_root_id') = ?1
                    OR json_extract(payload_json, '$.active_workspace_entry.execution_root') = ?2
                    OR json_extract(payload_json, '$.worktree_session.worktree_path') = ?2
                    OR instr(json_extract(payload_json, '$.worktree_session.worktree_path'), ?2 || '/') = 1))
              OR EXISTS(SELECT 1 FROM tasks
                 WHERE status NOT IN ('completed','failed','cancelled')
                   AND (?7 IS NULL OR owner_agent_id = ?7)
                   AND (
                     json_extract(payload_json, '$.detail.execution_root_id') = ?1
                     OR json_extract(payload_json, '$.detail.workdir') = ?2
                     OR instr(json_extract(payload_json, '$.detail.workdir'), ?2 || '/') = 1
                     OR instr(json_extract(payload_json, '$.detail.worktree.worktree_path'), ?2 || '/') = 1
                     OR (
                       (json_extract(payload_json, '$.detail.worktree.registration.execution_root_id') = ?1
                        OR json_extract(payload_json, '$.detail.worktree.worktree_path') = ?2)
                       AND NOT COALESCE(
                         task_id = ?3 AND owner_agent_id = ?4
                         AND json_extract(payload_json, '$.detail.worktree.registration.execution_root_id') = ?1
                         AND json_extract(payload_json, '$.detail.worktree.registration.generation_token') = ?5,
                         0
                       )
                     )
                   ))",
            params![
                root.execution_root_id,
                root.filesystem_path.to_str().context("non-UTF-8 worktree path")?,
                finishing_key.map(|(task, _)| task),
                finishing_key.map(|(_, owner)| owner),
                generation.map(|generation| generation.token.as_str()),
                include_occupancies,
                holder,
            ],
            |row| row.get(0),
        )?)
    }

    pub(crate) fn archive_worktree_if_current_with_task(
        &self,
        expected: &ExecutionRootEntry,
        finishing_task: Option<WorktreeCleanupTask<'_>>,
    ) -> Result<()> {
        self.db.write_workspace_context(|tx, ready| {
            Self::require_task_cleanup_authority(tx, expected, finishing_task)?;
            Self::require_retirable_on(tx, expected, finishing_task.map(WorktreeCleanupTask::key))?;
            let mut archived = expected.clone();
            archived.removed_at = Some(Utc::now());
            let previous = upsert_execution_root_entry_tx(tx, &archived)?;
            let change = ready
                .then(|| {
                    WorkspaceContextChange::roots(tx, &archived.workspace_id, previous.as_deref())
                })
                .transpose()?;
            Ok(((), change))
        })
    }

    /// Look up an execution root entry by its `execution_root_id`.
    pub fn get(&self, execution_root_id: &str) -> Result<Option<ExecutionRootEntry>> {
        self.db
            .with_read(|connection| Self::get_on(&connection, execution_root_id))
    }

    pub(crate) fn get_for_preparation(
        &self,
        execution_root_id: &str,
    ) -> Result<Option<ExecutionRootEntry>> {
        self.db
            .read_for_preparation(|tx| Self::get_on(tx, execution_root_id))
    }

    pub(crate) fn get_on(
        connection: &Connection,
        execution_root_id: &str,
    ) -> Result<Option<ExecutionRootEntry>> {
        connection
            .query_row(
                "SELECT payload_json FROM execution_root_entries
                 WHERE execution_root_id = ?1",
                [execution_root_id],
                |row| row.get::<_, String>(0),
            )
            .optional()?
            .map(|payload| decode_execution_root_entry_payload(&payload))
            .transpose()
    }

    /// Soft-delete: mark an execution root entry as removed.
    pub fn mark_removed(&self, execution_root_id: &str) -> Result<bool> {
        let now = crate::runtime_db::migrations::timestamp(Utc::now());
        self.db.write_workspace_context(|tx, ready| {
            // Read the current payload, set removed_at, and write it back
            // so that reads via decode_execution_root_entry_payload see the change.
            let existing: Option<(String, String)> = tx
                .query_row(
                    "SELECT workspace_id, payload_json FROM execution_root_entries
                     WHERE execution_root_id = ?1 AND removed_at IS NULL",
                    [execution_root_id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            let Some((workspace_id, payload)) = existing else {
                return Ok((false, None));
            };
            let mut json: serde_json::Value = serde_json::from_str(&payload)?;
            json["removed_at"] = serde_json::Value::String(now.clone());
            let updated_payload = serde_json::to_string(&json)?;
            let n = tx.execute(
                "UPDATE execution_root_entries
                 SET removed_at = ?1, payload_json = ?2
                 WHERE execution_root_id = ?3 AND removed_at IS NULL",
                params![now, updated_payload, execution_root_id],
            )?;
            let changed = n > 0;
            let change = (ready && changed)
                .then(|| WorkspaceContextChange::roots(tx, &workspace_id, None))
                .transpose()?;
            Ok((changed, change))
        })
    }

    /// Return all non-removed entries for a workspace.
    pub fn active_for_workspace(&self, workspace_id: &str) -> Result<Vec<ExecutionRootEntry>> {
        self.db
            .with_read(|connection| active_execution_roots_on(&connection, workspace_id))
    }

    /// Return all entries, including removed tombstones, in stable order.
    pub fn latest_all(&self) -> Result<Vec<ExecutionRootEntry>> {
        self.db.with_read(|connection| {
            let mut statement = connection.prepare(
                "SELECT payload_json FROM execution_root_entries
             ORDER BY created_at ASC, execution_root_id ASC",
            )?;
            let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
            rows.map(|row| decode_execution_root_entry_payload(&row?))
                .collect()
        })
    }

    /// Project lightweight `FileRoot` metadata from normalized scalar columns
    /// without reading or JSON-decoding `payload_json`.
    pub fn latest_all_file_roots(&self) -> Result<Vec<crate::system::FileRoot>> {
        self.db.with_read(|connection| {
            let mut statement = connection.prepare(
                "SELECT execution_root_id, workspace_id, filesystem_path, root_kind,
                        removed_at IS NOT NULL
                 FROM execution_root_entries
                 ORDER BY created_at ASC, execution_root_id ASC",
            )?;
            let rows = statement.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, bool>(4)?,
                ))
            })?;
            let mut roots = Vec::new();
            for row in rows {
                let (execution_root_id, workspace_id, filesystem_path, root_kind_raw, removed) =
                    row?;
                let kind = match root_kind_raw.as_str() {
                    "canonical_root" => crate::system::WorkspaceProjectionKind::CanonicalRoot,
                    "git_worktree_root" => crate::system::WorkspaceProjectionKind::GitWorktreeRoot,
                    other => serde_json::from_value(serde_json::Value::String(other.to_owned()))
                        .with_context(|| {
                            format!("decoding execution_root_entries.root_kind: {other}")
                        })?,
                };
                roots.push(crate::system::FileRoot {
                    workspace_id,
                    execution_root_id,
                    filesystem_path: std::path::PathBuf::from(filesystem_path),
                    kind,
                    removed,
                });
            }
            Ok(roots)
        })
    }
}

pub(crate) struct IdentityRenameFacts {
    pub scope: ContextScopeFacts,
    pub scheduler_events: super::current_query::SchedulerEventFacts,
}

/// Called only after checking that no canonical identity exists. Check by
/// owner key, not by references to the ID or by whether the records are live.
fn reject_unowned_agent_records_on(connection: &Connection, agent_id: &str) -> Result<()> {
    let claims_incarnation: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM agent_episode_continuity WHERE agent_id = ?1)
             OR EXISTS(SELECT 1 FROM queue_entries
                       WHERE agent_id = ?1 AND identity_incarnation > 0)
             OR EXISTS(SELECT 1 FROM audit_events
                       WHERE agent_id = ?1 AND identity_incarnation > 0)
             OR EXISTS(SELECT 1 FROM current_read_prune_tombstones WHERE agent_id = ?1)
             OR EXISTS(SELECT 1 FROM dispatch_memory_checkpoints WHERE agent_id = ?1)
             OR EXISTS(SELECT 1 FROM dispatch_memory_legacy_dispatches WHERE agent_id = ?1)
             OR EXISTS(SELECT 1 FROM control_cancellation_obligations WHERE agent_id = ?1)
             OR EXISTS(SELECT 1 FROM task_stop_effects WHERE agent_id = ?1)
             OR EXISTS(SELECT 1 FROM episode_continuity_seeds
                       WHERE agent_id = ?1 AND identity_incarnation > 0)",
        [agent_id],
        |row| row.get(0),
    )?;
    anyhow::ensure!(
        !claims_incarnation,
        "agent_ownership_inconsistent: agent {agent_id} has incarnation evidence without a canonical identity"
    );
    let has_unowned_records: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM agent_states WHERE agent_id = ?1)
             OR EXISTS(SELECT 1 FROM episode_continuity_seeds WHERE agent_id = ?1)
             OR EXISTS(SELECT 1 FROM work_items WHERE agent_id = ?1)
             OR EXISTS(SELECT 1 FROM tasks WHERE owner_agent_id = ?1)
             OR EXISTS(SELECT 1 FROM briefs WHERE agent_id = ?1)
             OR EXISTS(SELECT 1 FROM messages WHERE agent_id = ?1)
             OR EXISTS(SELECT 1 FROM queue_entries WHERE agent_id = ?1)
             OR EXISTS(SELECT 1 FROM audit_events WHERE agent_id = ?1)
             OR EXISTS(SELECT 1 FROM work_item_continuations WHERE agent_id = ?1)
             OR EXISTS(SELECT 1 FROM turn_records WHERE agent_id = ?1)
             OR EXISTS(SELECT 1 FROM execution_protocol_partitions WHERE agent_id = ?1)
             OR EXISTS(SELECT 1 FROM execution_protocol_work_items WHERE agent_id = ?1)
             OR EXISTS(SELECT 1 FROM execution_protocol_attempts WHERE agent_id = ?1)
             OR EXISTS(SELECT 1 FROM execution_protocol_outcomes WHERE agent_id = ?1)
             OR EXISTS(SELECT 1 FROM task_result_settlements WHERE agent_id = ?1)
             OR EXISTS(SELECT 1 FROM timers WHERE agent_id = ?1)
             OR EXISTS(SELECT 1 FROM wait_conditions WHERE agent_id = ?1)
             OR EXISTS(SELECT 1 FROM external_triggers WHERE target_agent_id = ?1)",
        [agent_id],
        |row| row.get(0),
    )?;
    anyhow::ensure!(
        !has_unowned_records,
        "agent_orphan_records: agent {agent_id} has retained records without a canonical identity"
    );
    Ok(())
}

fn require_new_agent_scope_on(connection: &Connection, agent_id: &str) -> Result<()> {
    let exists: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM agent_identities WHERE agent_id = ?1)",
        [agent_id],
        |row| row.get(0),
    )?;
    anyhow::ensure!(
        !exists,
        "agent_identity_conflict: agent {agent_id} already exists"
    );
    reject_unowned_agent_records_on(connection, agent_id)
}

#[cfg(all(test, holon_lib_test_shard = "d"))]
thread_local! {
    // Per-thread for current-thread Tokio fixtures; exclude setup and audit reads.
    pub(crate) static IDENTITY_POINT_READS_AND_DECODES: std::cell::Cell<(usize, usize)> =
        const { std::cell::Cell::new((0, 0)) };
}

impl AgentIdentityRepository<'_> {
    pub fn upsert(&self, record: &AgentIdentityRecord) -> Result<()> {
        self.db
            .transaction(|tx| upsert_agent_identity_tx(tx, record))
    }

    pub fn create_with_bootstrap(
        &self,
        identity: &AgentIdentityRecord,
        bootstrap: &AgentBootstrapRecord,
    ) -> Result<()> {
        self.create_with_bootstrap_and_relations(
            identity,
            bootstrap,
            &AgentCanonicalRecordSet::default(),
        )
    }

    pub fn create_with_bootstrap_and_relations(
        &self,
        identity: &AgentIdentityRecord,
        bootstrap: &AgentBootstrapRecord,
        relations: &AgentCanonicalRecordSet,
    ) -> Result<()> {
        self.db.transaction(|tx| {
            require_new_agent_scope_on(tx, &identity.agent_id)?;
            upsert_agent_identity_tx(tx, identity)?;
            upsert_agent_bootstrap_tx(
                tx,
                &bootstrap.clone().for_incarnation(identity.incarnation),
            )?;
            upsert_canonical_record_set_tx(tx, relations)
        })
    }

    pub fn create_with_relations(
        &self,
        identity: &AgentIdentityRecord,
        relations: &AgentCanonicalRecordSet,
    ) -> Result<()> {
        self.db.transaction(|tx| {
            require_new_agent_scope_on(tx, &identity.agent_id)?;
            upsert_agent_identity_tx(tx, identity)?;
            upsert_canonical_record_set_tx(tx, relations)
        })
    }

    /// Create a supervised child identity only while its originating parent task
    /// has not already reached a terminal state (#5526). Prevents an orphan child
    /// and broken task link when concurrent cancellation or interruption finishes
    /// the parent task before child identity creation commits.
    pub(crate) fn create_child_with_active_task_relations(
        &self,
        identity: &AgentIdentityRecord,
        relations: &AgentCanonicalRecordSet,
        parent_agent_id: &str,
        delegated_task_id: &str,
    ) -> Result<()> {
        self.db.transaction(|tx| {
            let task_payload: Option<String> = tx
                .query_row(
                    "SELECT payload_json FROM tasks WHERE task_id = ?1",
                    [delegated_task_id],
                    |row| row.get(0),
                )
                .optional()?;
            let Some(task_payload) = task_payload else {
                anyhow::bail!("supervised_invocation_missing_parent_task");
            };
            let current = decode_task_payload(&task_payload)?;
            anyhow::ensure!(
                current.agent_id == parent_agent_id,
                "supervised_invocation_task_owner_mismatch"
            );
            anyhow::ensure!(
                is_active_task_status(&current.status),
                "supervised_invocation_parent_task_not_active_child"
            );
            require_new_agent_scope_on(tx, &identity.agent_id)?;
            upsert_agent_identity_tx(tx, identity)?;
            upsert_canonical_record_set_tx(tx, relations)
        })
    }

    /// Fixture for historical binding read-side tests, not a runtime creation path.
    #[cfg(test)]
    pub(crate) fn create_legacy_materialized_with_relations(
        &self,
        identity: &AgentIdentityRecord,
        relations: &AgentCanonicalRecordSet,
    ) -> Result<()> {
        self.db.transaction(|tx| {
            let exists: bool = tx.query_row(
                "SELECT EXISTS (SELECT 1 FROM agent_identities WHERE agent_id = ?1)",
                [&identity.agent_id],
                |row| row.get(0),
            )?;
            anyhow::ensure!(
                !exists,
                "agent_identity_conflict: agent {} already exists",
                identity.agent_id
            );
            super::episode_snapshot::bind_unbound_episode_continuity_tx(tx, identity, Utc::now())?;
            upsert_agent_identity_tx(tx, identity)?;
            upsert_canonical_record_set_tx(tx, relations)
        })
    }

    /// Replaces a fully deleted tombstone with a fresh Active identity for
    /// the same agent id: a new incarnation. Requires the latest deletion
    /// job to be `Completed`, flips the identity reservation back to
    /// `active` in the same transaction, resets per-agent runtime
    /// projections so no previous-incarnation state leaks, writes the fresh
    /// bootstrap and canonical relations, and appends the `agent_recreated`
    /// audit boundary event. This is the only sanctioned retired -> active
    /// reservation transition; the builder callback receives the tombstone
    /// and must return the fresh Active record with `incarnation` and
    /// `revision` continued monotonically.
    pub(crate) fn reincarnate_with_bootstrap_and_relations(
        &self,
        agent_id: &str,
        requested_by: &str,
        ledger: &crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger,
        build: impl Fn(
            &AgentIdentityRecord,
        ) -> (
            AgentIdentityRecord,
            AgentBootstrapRecord,
            AgentCanonicalRecordSet,
        ),
    ) -> Result<AgentIdentityRecord> {
        self.db.transaction(|tx| {
            let payload = tx
                .query_row(
                    "SELECT payload_json FROM agent_identities WHERE agent_id = ?1",
                    [agent_id],
                    |row| row.get::<_, String>(0),
                )
                .optional()?;
            let Some(payload) = payload else {
                reject_unowned_agent_records_on(tx, agent_id)?;
                anyhow::bail!("agent_reincarnation_rejected: agent {agent_id} not found");
            };
            let tombstone = decode_agent_identity_payload(&payload)?;
            if tombstone.status != AgentRegistryStatus::Deleted {
                return Err(anyhow!(
                    "agent_reincarnation_rejected: agent {agent_id} is {:?}, not deleted",
                    tombstone.status
                ));
            }
            let job_payload = tx
                .query_row(
                    "SELECT payload_json FROM agent_deletion_jobs WHERE agent_id = ?1",
                    [agent_id],
                    |row| row.get::<_, String>(0),
                )
                .optional()?;
            let job: Option<AgentDeletionJob> = job_payload
                .map(|payload| {
                    serde_json::from_str(&payload).context("decoding agent deletion job payload")
                })
                .transpose()?;
            let job = job.ok_or_else(|| {
                anyhow!("agent_reincarnation_rejected: agent {agent_id} has no deletion job")
            })?;
            if job.status != AgentDeletionStatus::Completed {
                return Err(anyhow!(
                    "agent_reincarnation_rejected: agent {agent_id} deletion job is {:?}",
                    job.status
                ));
            }
            super::agent_deletion_cleanup::assert_private_history_cleared_tx(tx, agent_id)?;
            anyhow::ensure!(
                !tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM pending_artifact_deletions WHERE agent_id = ?1)",
                    [agent_id],
                    |row| row.get::<_, bool>(0),
                )?,
                "agent_reincarnation_rejected: agent {agent_id} has pending artifact deletions"
            );
            let (identity, bootstrap, relations) = build(&tombstone);
            anyhow::ensure!(
                identity.agent_id == tombstone.agent_id,
                "agent_reincarnation_rejected: fresh identity agent id mismatch"
            );
            anyhow::ensure!(
                identity.status == AgentRegistryStatus::Active,
                "agent_reincarnation_rejected: fresh identity must be active"
            );
            anyhow::ensure!(
                identity.incarnation == tombstone.incarnation.saturating_add(1),
                "agent_reincarnation_rejected: incarnation must continue monotonically"
            );
            anyhow::ensure!(
                identity.revision > tombstone.revision,
                "agent_reincarnation_rejected: revision must continue monotonically"
            );
            release_agent_identity_reservation_tx(tx, agent_id)?;
            upsert_agent_identity_tx(tx, &identity)?;
            // Fresh per-agent runtime projections: the previous
            // incarnation's live state must never leak into the new one.
            tx.execute(
                "DELETE FROM agent_states WHERE agent_id = ?1",
                params![agent_id],
            )?;
            tx.execute(
                "DELETE FROM agent_bootstraps WHERE agent_id = ?1",
                params![agent_id],
            )?;
            tx.execute(
                "DELETE FROM agent_lineages WHERE child_agent_id = ?1",
                params![agent_id],
            )?;
            tx.execute(
                "DELETE FROM agent_supervisions WHERE child_agent_id = ?1",
                params![agent_id],
            )?;
            upsert_agent_bootstrap_tx(tx, &bootstrap.for_incarnation(identity.incarnation))?;
            upsert_canonical_record_set_tx(tx, &relations)?;
            let scope = crate::runtime::resident_input_evidence::InputEvidenceScope {
                agent_id: identity.agent_id.clone(),
                identity_incarnation: identity.incarnation,
            };
            {
                use super::current_read_writes::{CurrentFamily, OriginalCurrentWrites};

                let event = AuditEvent::legacy(
                    "agent_recreated",
                    serde_json::json!({
                        "agent_id": agent_id,
                        "incarnation": identity.incarnation,
                        "previous_deleted_at": tombstone.deleted_at,
                        "deletion_id": job.deletion_id,
                        "requested_by": requested_by,
                    }),
                );
                // The fresh identity is active in this TX; observe the original
                // Event address before its writer allocates the final sequence.
                let current = OriginalCurrentWrites::prepare(tx, &scope, ledger, |visit| {
                    visit(CurrentFamily::Event, &event.id)
                })?
                .context("agent reincarnation requires the Current source")?;
                let (ack, _) = append_audit_event_ack_tx(tx, Some(agent_id), &event)?;
                current.finish_with_audit_acks(std::slice::from_ref(&ack), |visit| {
                    visit(CurrentFamily::Event, &event.id)
                })?;
            }
            Ok(identity)
        })
    }

    pub fn tombstone_with_closed_supervision(&self, agent_id: &str) -> Result<AgentIdentityRecord> {
        self.db.transaction(|tx| {
            let payload = tx
                .query_row(
                    "SELECT payload_json FROM agent_identities WHERE agent_id = ?1",
                    [agent_id],
                    |row| row.get::<_, String>(0),
                )
                .optional()?
                .ok_or_else(|| anyhow!("agent {agent_id} not found"))?;
            let mut identity = decode_agent_identity_payload(&payload)?;
            if identity.status != AgentRegistryStatus::Deleted {
                let now = std::cmp::max(
                    Utc::now(),
                    identity.updated_at + chrono::Duration::nanoseconds(1),
                );
                identity.status = AgentRegistryStatus::Deleted;
                identity.deleted_at = Some(now);
                identity.updated_at = now;
                identity.revision = identity.revision.saturating_add(1);
                upsert_agent_identity_tx(tx, &identity)?;
            }
            transition_supervision_state_tx(
                tx,
                agent_id,
                AgentSupervisionState::Closed,
                identity.revision,
                identity.updated_at,
            )?;
            Ok(identity)
        })
    }

    pub fn latest_all(&self) -> Result<Vec<AgentIdentityRecord>> {
        self.db
            .with_read(|connection| holon_storage::agent_registry::agent_identities_on(connection))
    }

    pub(crate) fn next_legacy_deletion_scan_batch(
        &self,
        limit: usize,
    ) -> Result<LegacyDeletionScanBatch> {
        const CURSOR_KEY: &str = "legacy_deletion_repair_cursor";
        if limit == 0 {
            return Ok(LegacyDeletionScanBatch {
                identities: Vec::new(),
                start_cursor: None,
                cursor: None,
            });
        }
        self.db.transaction(|tx| {
            let cursor = tx
                .query_row(
                    "SELECT value FROM runtime_metadata WHERE key = ?1",
                    [CURSOR_KEY],
                    |row| row.get::<_, String>(0),
                )
                .optional()?;
            let payloads = {
                let mut statement = tx.prepare(
                    "SELECT payload_json
                     FROM agent_identities
                     WHERE agent_id > ?1
                     ORDER BY agent_id ASC
                     LIMIT ?2",
                )?;
                let rows = statement
                    .query_map(
                        params![
                            cursor.as_deref().unwrap_or_default(),
                            i64::try_from(limit).unwrap_or(i64::MAX)
                        ],
                        |row| row.get::<_, String>(0),
                    )?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                rows
            };
            if payloads.is_empty() {
                tx.execute("DELETE FROM runtime_metadata WHERE key = ?1", [CURSOR_KEY])?;
                return Ok(LegacyDeletionScanBatch {
                    identities: Vec::new(),
                    start_cursor: cursor,
                    cursor: None,
                });
            }
            let identities = payloads
                .into_iter()
                .map(|payload| decode_agent_identity_payload(&payload))
                .collect::<Result<Vec<_>>>()?;
            let next_cursor = identities
                .last()
                .map(|identity| identity.agent_id.clone())
                .expect("non-empty identity scan batch has a cursor");
            Ok(LegacyDeletionScanBatch {
                identities,
                start_cursor: cursor,
                cursor: Some(next_cursor),
            })
        })
    }

    pub(crate) fn commit_legacy_deletion_scan_batch(
        &self,
        batch: &LegacyDeletionScanBatch,
    ) -> Result<()> {
        const CURSOR_KEY: &str = "legacy_deletion_repair_cursor";
        let Some(next_cursor) = batch.cursor.as_deref() else {
            return Ok(());
        };
        self.db.transaction(|tx| {
            let current_cursor = tx
                .query_row(
                    "SELECT value FROM runtime_metadata WHERE key = ?1",
                    [CURSOR_KEY],
                    |row| row.get::<_, String>(0),
                )
                .optional()?;
            anyhow::ensure!(
                current_cursor == batch.start_cursor,
                "legacy deletion repair cursor changed while processing batch"
            );
            let now = timestamp(Utc::now());
            tx.execute(
                "INSERT INTO runtime_metadata (key, value, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?3)
                 ON CONFLICT(key) DO UPDATE SET
                   value = excluded.value,
                   updated_at = excluded.updated_at",
                params![CURSOR_KEY, next_cursor, now],
            )?;
            Ok(())
        })
    }

    pub fn latest(&self, agent_id: &str) -> Result<Option<AgentIdentityRecord>> {
        self.db.with_read(|connection| {
            let identity = holon_storage::agent_registry::agent_identity_on(&connection, agent_id)?;
            #[cfg(all(test, holon_lib_test_shard = "d"))]
            IDENTITY_POINT_READS_AND_DECODES.with(|counts| {
                let (reads, decodes) = counts.get();
                counts.set((reads + 1, decodes + usize::from(identity.is_some())));
            });
            Ok(identity)
        })
    }

    pub(crate) fn reject_unowned_direct_access(&self, agent_id: &str) -> Result<()> {
        self.db.with_read(|connection| {
            let exists: bool = connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM agent_identities WHERE agent_id = ?1)",
                [agent_id],
                |row| row.get(0),
            )?;
            if !exists {
                reject_unowned_agent_records_on(&connection, agent_id)?;
            }
            Ok(())
        })
    }

    pub(crate) fn latest_for_mutation(
        &self,
        agent_id: &str,
    ) -> Result<Option<AgentIdentityRecord>> {
        self.db.read_for_preparation(|tx| {
            holon_storage::agent_registry::agent_identity_on(tx, agent_id)
        })
    }

    pub(crate) fn rename(
        &self,
        before: &AgentIdentityRecord,
        requested_name: &str,
        actor: &str,
        declared_caller: Option<&str>,
        operation_id: &str,
    ) -> Result<IdentityRenameFacts> {
        let name = normalize_agent_name(requested_name)?;
        self.db.transaction(|tx| {
            let agent_id = &before.agent_id;
            let mut identity = holon_storage::agent_registry::agent_identity_on(tx, agent_id)?
                .ok_or_else(|| anyhow!("agent {agent_id} not found"))?;
            anyhow::ensure!(
                identity == *before && identity.status == AgentRegistryStatus::Active,
                "agent {agent_id} identity changed before rename"
            );
            let previous_name = identity.name.clone();
            let now = std::cmp::max(
                Utc::now(),
                identity.updated_at + chrono::Duration::nanoseconds(1),
            );
            identity.name = Some(name.clone());
            identity.revision = identity.revision.saturating_add(1);
            identity.updated_at = now;
            upsert_agent_identity_tx(tx, &identity)?;
            let mut event = AuditEvent::legacy(
                "agent_renamed",
                serde_json::json!({
                    "agent_id": agent_id,
                    "actor": actor,
                    "caller": declared_caller,
                    "previous_name": previous_name,
                    "name": identity.name,
                }),
            );
            event.id = operation_id.to_owned();
            append_audit_event_tx(tx, Some(agent_id), &event)?;
            let facts = ContextDurableRead::new(tx, agent_id).scope_facts()?;
            anyhow::ensure!(
                facts.identity.as_ref() == Some(&identity),
                "rename readback differs from the written identity"
            );
            Ok(IdentityRenameFacts {
                scope: facts,
                scheduler_events: super::current_query::SchedulerEventFacts::read(tx, agent_id)?,
            })
        })
    }

    pub(crate) fn recover_rename(
        &self,
        before: &AgentIdentityRecord,
        operation_id: &str,
    ) -> Result<Option<IdentityRenameFacts>> {
        self.db.read_for_preparation(|tx| {
            let receipt = audit_event_by_id_tx(tx, Some(&before.agent_id), operation_id)?;
            let facts = ContextDurableRead::new(tx, &before.agent_id).scope_facts()?;
            let current = facts.identity.as_ref().context("rename identity missing")?;
            match receipt {
                Some(event) => {
                    anyhow::ensure!(
                        event.id == operation_id
                            && event.kind == "agent_renamed"
                            && event.data["previous_name"].as_str() == before.name.as_deref()
                            && event.data["name"].as_str() == current.name.as_deref()
                            && current.incarnation == before.incarnation
                            && current.status == AgentRegistryStatus::Active
                            && current.revision == before.revision.saturating_add(1),
                        "rename receipt differs from the original identity"
                    );
                    Ok(Some(IdentityRenameFacts {
                        scope: facts,
                        scheduler_events: super::current_query::SchedulerEventFacts::read(
                            tx,
                            &before.agent_id,
                        )?,
                    }))
                }
                None => {
                    anyhow::ensure!(
                        current == before,
                        "rename outcome is unknown: identity changed without its original audit"
                    );
                    Ok(None)
                }
            }
        })
    }
}

impl AgentBootstrapRepository<'_> {
    pub fn upsert(&self, record: &AgentBootstrapRecord) -> Result<()> {
        self.db
            .transaction(|tx| upsert_agent_bootstrap_tx(tx, record))
    }

    pub(crate) fn update_if_current(
        &self,
        record: &AgentBootstrapRecord,
        expected_revision: u64,
        expected_incarnation: u64,
    ) -> Result<()> {
        self.db.transaction(|tx| {
            let payload: String = tx.query_row(
                "SELECT payload_json FROM agent_identities WHERE agent_id = ?1",
                [&record.agent_id],
                |row| row.get(0),
            )?;
            let identity = decode_agent_identity_payload(&payload)?;
            anyhow::ensure!(
                identity.status == AgentRegistryStatus::Active
                    && identity.incarnation == expected_incarnation
                    && match record.incarnation {
                        Some(value) => value == expected_incarnation,
                        None => expected_incarnation == 1,
                    },
                "agent_bootstrap_stale_identity"
            );
            let payload: String = tx.query_row(
                "SELECT payload_json FROM agent_bootstraps WHERE agent_id = ?1",
                [&record.agent_id],
                |row| row.get(0),
            )?;
            let current: AgentBootstrapRecord = serde_json::from_str(&payload)?;
            anyhow::ensure!(
                current.revision == expected_revision
                    && current.created_at == record.created_at
                    && current.incarnation == record.incarnation,
                "agent_bootstrap_stale_revision"
            );
            upsert_agent_bootstrap_tx(tx, record)
        })
    }

    pub fn latest(&self, agent_id: &str) -> Result<Option<AgentBootstrapRecord>> {
        self.db.with_read(|connection| {
            connection
                .query_row(
                    "SELECT payload_json FROM agent_bootstraps WHERE agent_id = ?1",
                    [agent_id],
                    |row| row.get::<_, String>(0),
                )
                .optional()?
                .map(|payload| {
                    serde_json::from_str(&payload).context("decoding agent bootstrap payload")
                })
                .transpose()
        })
    }

    /// Bootstrap records whose frontier step never recorded a result, i.e.
    /// installs interrupted by a request cancellation or a process restart.
    /// The startup sweep re-kicks these; records whose frontier already
    /// recorded a failure stay untouched until an explicit repair.
    pub fn pending_frontier(&self) -> Result<Vec<AgentBootstrapRecord>> {
        self.db.with_read(|connection| {
            let mut statement = connection
                .prepare("SELECT payload_json FROM agent_bootstraps")
                .context("preparing agent bootstrap pending scan")?;
            let rows = statement
                .query_map([], |row| row.get::<_, String>(0))
                .context("querying agent bootstrap pending scan")?;
            let mut records = Vec::new();
            for payload in rows {
                let payload = payload?;
                let record: AgentBootstrapRecord = serde_json::from_str(&payload)
                    .with_context(|| "decoding agent bootstrap payload")?;
                if record.frontier_step_pending() {
                    records.push(record);
                }
            }
            Ok(records)
        })
    }
}

/// Used before filesystem inspection and again in the fenced admission transaction.
///
/// Explicit safe cleanup is decoupled from supervision (#5526): validates the
/// runtime-bound caller's liveness, incarnation, and `AgentCreation` capability
/// first (disclosing nothing about the target on failure), then applies the
/// shared runtime target judgment.
pub(crate) fn validate_parent_cleanup_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    caller_agent_id: &str,
    expected_incarnation: u64,
    caller_incarnation: u64,
) -> Result<()> {
    super::safe_cleanup::validate_agent_cleanup_caller_tx(tx, caller_agent_id, caller_incarnation)?;
    super::safe_cleanup::evaluate_safe_cleanup_tx(
        tx,
        agent_id,
        expected_incarnation,
        None,
        Some(caller_agent_id),
    )?
    .into_admission_result(expected_incarnation)
}

/// Control-plane safe cleanup admission (#4770, #5526): shares the exact same
/// runtime target judgment and independent evidence cross-check as `DeleteAgent`,
/// authorized by control-plane authentication.
pub(crate) fn validate_control_plane_cleanup_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    expected_incarnation: u64,
) -> Result<()> {
    super::safe_cleanup::evaluate_safe_cleanup_tx(tx, agent_id, expected_incarnation, None, None)?
        .into_admission_result(expected_incarnation)
}

/// Count lineage children still attached to a parent identity at abandonment
/// time, covering both canonical lineage rows and legacy identity payloads.
pub(super) fn count_retained_lineage_children_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
) -> Result<u64> {
    let canonical = tx.query_row(
        "SELECT COUNT(*) FROM agent_lineages WHERE parent_agent_id = ?1",
        [agent_id],
        |row| row.get::<_, i64>(0),
    )?;
    let legacy = tx.query_row(
        "SELECT COUNT(*) FROM agent_identities
         WHERE agent_id != ?1
           AND (
               json_extract(payload_json, '$.lineage_parent_agent_id') = ?1
               OR json_extract(payload_json, '$.parent_agent_id') = ?1
           )",
        [agent_id],
        |row| row.get::<_, i64>(0),
    )?;
    Ok(u64::try_from(canonical.saturating_add(legacy)).unwrap_or(u64::MAX))
}

pub(crate) fn ensure_agent_deletion_tx(
    tx: &Transaction<'_>,
    request: &AgentDeletionRequest,
) -> Result<(AgentIdentityRecord, AgentDeletionJob, bool)> {
    ensure_agent_deletion_inner_tx(tx, request, None)
}

/// Freeze the original deletion identity and clock in its enclosing receipt.
/// The original authorization/idempotent branches remain in the same TX.
pub(crate) fn ensure_agent_deletion_at_tx(
    tx: &Transaction<'_>,
    request: &AgentDeletionRequest,
    deletion_id: &str,
    prepared_at: DateTime<Utc>,
) -> Result<(AgentIdentityRecord, AgentDeletionJob, bool)> {
    anyhow::ensure!(
        !deletion_id.trim().is_empty(),
        "empty original deletion identity"
    );
    ensure_agent_deletion_inner_tx(tx, request, Some((deletion_id, prepared_at)))
}

fn ensure_agent_deletion_inner_tx(
    tx: &Transaction<'_>,
    request: &AgentDeletionRequest,
    creation: Option<(&str, DateTime<Utc>)>,
) -> Result<(AgentIdentityRecord, AgentDeletionJob, bool)> {
    let agent_id = &request.agent_id;
    // Validate runtime-bound caller capability before inspecting target existence
    // so unauthorized callers never learn whether a target identity exists (#5526).
    if let AgentDeletionAdmission::SupervisingParent {
        parent_agent_id,
        expected_incarnation,
        parent_incarnation,
    } = &request.admission
    {
        validate_parent_cleanup_tx(
            tx,
            agent_id,
            parent_agent_id,
            *expected_incarnation,
            *parent_incarnation,
        )?;
    }
    if let AgentDeletionAdmission::ControlPlaneCleanup {
        expected_incarnation,
    } = &request.admission
    {
        validate_control_plane_cleanup_tx(tx, agent_id, *expected_incarnation)?;
    }

    let payload = tx
        .query_row(
            "SELECT payload_json FROM agent_identities WHERE agent_id = ?1",
            [agent_id],
            |row| row.get::<_, String>(0),
        )
        .optional()?;
    let payload = match payload {
        Some(payload) => payload,
        None if matches!(
            request.admission,
            AgentDeletionAdmission::TerminalEphemeralChild { .. }
        ) =>
        {
            return Err(TerminalChildDeletionAdmissionRejected::new(
                agent_id,
                "identity not found",
            )
            .into());
        }
        None => return Err(anyhow!("agent {agent_id} not found")),
    };
    let mut identity = decode_agent_identity_payload(&payload)?;

    let existing_job = tx
        .query_row(
            "SELECT payload_json FROM agent_deletion_jobs WHERE agent_id = ?1",
            [agent_id],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .map(|payload| {
            serde_json::from_str::<AgentDeletionJob>(&payload)
                .context("decoding existing agent deletion job payload")
        })
        .transpose()?;

    if identity.status != AgentRegistryStatus::Active {
        let should_transition = if identity.status == AgentRegistryStatus::Deleting {
            !super::agent_relations::canonical_relations_from_connection(tx, agent_id)?
                .and_then(|r| r.supervision)
                .is_some_and(|s| s.state == AgentSupervisionState::Closed)
        } else {
            true
        };
        if should_transition {
            transition_supervision_state_tx(
                tx,
                agent_id,
                match identity.status {
                    AgentRegistryStatus::Active => unreachable!(),
                    AgentRegistryStatus::Deleting => AgentSupervisionState::CleanupRequired,
                    AgentRegistryStatus::Deleted => AgentSupervisionState::Closed,
                },
                identity.revision,
                identity.updated_at,
            )?;
        }
        if let Some(job) = existing_job.as_ref() {
            if matches!(
                request.admission,
                AgentDeletionAdmission::TerminalEphemeralChild { .. }
                    | AgentDeletionAdmission::SupervisingParent { .. }
                    | AgentDeletionAdmission::ControlPlaneCleanup { .. }
            ) {
                return Ok((identity, job.clone(), false));
            }
            if identity.status != AgentRegistryStatus::Deleted
                || job.status != AgentDeletionStatus::Completed
                || job.mode == AgentDeletionMode::CleanupRepair
            {
                return Ok((identity, job.clone(), false));
            }
        }
    }

    let expected_identity_revision = match &request.admission {
        AgentDeletionAdmission::ExpectedRevision(revision) => *revision,
        AgentDeletionAdmission::SupervisingParent { .. } => identity.revision,
        AgentDeletionAdmission::ControlPlaneCleanup { .. } => identity.revision,
        AgentDeletionAdmission::TerminalEphemeralChild {
            parent_agent_id,
            task_id,
        } => {
            let reject = |reason| {
                anyhow::Error::new(TerminalChildDeletionAdmissionRejected::new(
                    agent_id, reason,
                ))
            };
            if identity.status == AgentRegistryStatus::Deleted {
                return Err(reject("identity is already deleted"));
            }
            if identity.kind != AgentKind::Child
                || identity.ownership() != AgentOwnership::ParentSupervised
            {
                return Err(reject("identity is not a parent-supervised child"));
            }
            let relations = canonical_relations_from_connection(tx, agent_id)?
                .ok_or_else(|| reject("canonical relation projection is missing"))?;
            if relations.resolution != AgentCanonicalResolution::Resolved {
                return Err(reject("canonical relations are not resolved"));
            }
            let lineage = relations
                .lineage
                .as_ref()
                .ok_or_else(|| reject("canonical lineage is missing"))?;
            let supervision = relations
                .supervision
                .as_ref()
                .ok_or_else(|| reject("canonical supervision is missing"))?;
            let durability = relations
                .durability
                .as_ref()
                .ok_or_else(|| reject("canonical durability is missing"))?;
            let lifecycle_attachment = relations
                .lifecycle_attachment
                .as_ref()
                .ok_or_else(|| reject("canonical lifecycle attachment is missing"))?;
            if lineage.parent_agent_id != *parent_agent_id
                || supervision.supervisor_agent_id != *parent_agent_id
                || supervision.delegated_from_task_id.as_deref() != Some(task_id.as_str())
                || durability.durability != AgentCanonicalDurability::Ephemeral
                || lifecycle_attachment.attachment != AgentLifecycleAttachment::SupervisionAttached
            {
                return Err(reject(&format!(
                    "canonical relations do not attach the child to parent task {task_id}"
                )));
            }
            let task_payload = tx
                .query_row(
                    "SELECT payload_json FROM tasks WHERE task_id = ?1",
                    [task_id],
                    |row| row.get::<_, String>(0),
                )
                .optional()?
                .ok_or_else(|| reject("delegated parent task is missing"))?;
            let task = decode_task_payload(&task_payload)?;
            if task.agent_id != *parent_agent_id {
                return Err(reject(
                    "delegated parent task owner does not match supervision",
                ));
            }
            if !matches!(
                task.kind,
                TaskKind::ChildAgentTask | TaskKind::SubagentTask | TaskKind::WorktreeSubagentTask
            ) {
                return Err(reject("delegated task is not a one-shot child task"));
            }
            if !is_terminal_task_status(&task.status) {
                return Err(reject("delegated parent task is not terminal"));
            }
            let delete_on_terminal = match task.recovery.as_ref() {
                Some(TaskRecoverySpec::ChildAgentTask {
                    lifecycle_disposition,
                    ..
                }) => *lifecycle_disposition == AgentLifecycleDisposition::DeleteOnTerminal,
                Some(TaskRecoverySpec::SubagentTask { .. })
                | Some(TaskRecoverySpec::WorktreeSubagentTask { .. })
                | None
                    if task.kind.is_child_agent() =>
                {
                    true
                }
                _ => false,
            };
            if !delete_on_terminal {
                return Err(reject(
                    "delegated task does not require deletion on terminal",
                ));
            }
            let detail_child_id = task
                .detail
                .as_ref()
                .and_then(|detail| detail.get("child_agent_id"))
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| reject("delegated task child identity link is missing"))?;
            if detail_child_id != agent_id {
                return Err(reject("delegated task child identity does not match"));
            }
            identity.revision
        }
    };

    if identity.revision != expected_identity_revision {
        return Err(anyhow!(
            "agent {agent_id} identity revision mismatch: expected {expected_identity_revision}, current {}",
            identity.revision
        ));
    }

    if let Some(job) = existing_job {
        anyhow::ensure!(
            identity.status == AgentRegistryStatus::Deleted
                || matches!(
                    job.status,
                    AgentDeletionStatus::Completed | AgentDeletionStatus::Abandoned
                ),
            "agent {agent_id} has a non-completed deletion job while its identity is active"
        );
        tx.execute(
            "DELETE FROM agent_deletion_jobs WHERE agent_id = ?1",
            params![agent_id],
        )?;
    }

    let now = std::cmp::max(
        creation.map_or_else(Utc::now, |(_, at)| at),
        identity.updated_at + chrono::Duration::nanoseconds(1),
    );
    let job = AgentDeletionJob {
        deletion_id: creation.map_or_else(crate::ids::agent_deletion_id, |(id, _)| id.to_owned()),
        agent_id: agent_id.to_string(),
        mode: if identity.status == AgentRegistryStatus::Deleted {
            AgentDeletionMode::CleanupRepair
        } else if matches!(
            request.admission,
            AgentDeletionAdmission::SupervisingParent { .. }
                | AgentDeletionAdmission::ControlPlaneCleanup { .. }
        ) {
            AgentDeletionMode::ParentCleanup
        } else {
            AgentDeletionMode::Delete
        },
        status: AgentDeletionStatus::Pending,
        phase: if identity.status == AgentRegistryStatus::Deleted {
            AgentDeletionPhase::Quiesce
        } else {
            AgentDeletionPhase::Fence
        },
        requested_by: request.requested_by.clone(),
        expected_identity_revision,
        cascade_supervised_children: request.cascade_supervised_children,
        archive_path: None,
        attempts: 0,
        last_error: None,
        failure_kind: None,
        required_input: None,
        abandon_cleanup: None,
        next_attempt_at: None,
        created_at: now,
        updated_at: now,
        completed_at: None,
        residue_verified_at: None,
        workspace_resume: None,
        workspace_conflict: None,
        workspace_conflict_resolution: None,
        workspace_conflict_resolutions: Vec::new(),
        workspace_reverify: None,
        policy_migration: None,
        force_delete_audit: None,
        cleanup_deferred: Vec::new(),
        execution_blockers: Vec::new(),
        quarantine: None,
    };
    commit_deletion_fence_tx(tx, &mut identity, &job)?;
    Ok((identity, job, true))
}

/// All admission modes have validated their authority under the writer transaction.
/// Publish the identity, job, handoff, ingress barrier and audit as one unit.
pub(super) fn commit_deletion_fence_tx(
    tx: &Transaction<'_>,
    identity: &mut AgentIdentityRecord,
    job: &AgentDeletionJob,
) -> Result<()> {
    let agent_id = job.agent_id.as_str();
    anyhow::ensure!(agent_id == identity.agent_id, "delete_target_mismatch");
    if identity.status == AgentRegistryStatus::Active {
        anyhow::ensure!(
            identity.kind != AgentKind::Default,
            "delete_target_forbidden: root agent"
        );
        anyhow::ensure!(
            identity.revision == job.expected_identity_revision,
            "identity_revision_changed"
        );
        super::deletion_admission::reconcile_tx(tx, identity)?;
        identity.status = AgentRegistryStatus::Deleting;
        identity.revision = identity
            .revision
            .checked_add(1)
            .ok_or_else(|| anyhow!("identity_revision_exhausted"))?;
        identity.updated_at = job.created_at;
        upsert_agent_identity_tx(tx, identity)?;
    }
    let keep_closed_supervision = identity.status == AgentRegistryStatus::Deleting
        && super::agent_relations::canonical_relations_from_connection(tx, agent_id)?
            .and_then(|r| r.supervision)
            .is_some_and(|s| s.state == AgentSupervisionState::Closed);
    if !keep_closed_supervision {
        transition_supervision_state_tx(
            tx,
            agent_id,
            if identity.status == AgentRegistryStatus::Deleted {
                AgentSupervisionState::Closed
            } else {
                AgentSupervisionState::CleanupRequired
            },
            identity.revision,
            identity.updated_at,
        )?;
    }
    insert_agent_deletion_job_tx(tx, job)?;
    if job.mode != AgentDeletionMode::CleanupRepair {
        tx.execute(
            "INSERT INTO deletion_handoffs(
                deletion_id, agent_id, incarnation, policy_version, identity_status, identity_phase
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                job.deletion_id,
                agent_id,
                identity.incarnation,
                super::agent_deletion_cleanup::handoff::CURRENT_DELETION_HANDOFF_POLICY_VERSION,
                enum_string(&job.status)?,
                enum_string(&job.phase)?,
            ],
        )?;
    }
    crate::runtime_db::agent_message_delivery::cancel_active_deliveries_for_target_tx(
        tx, agent_id,
    )?;
    super::evidence::append_audit_event_tx(
        tx,
        None,
        &crate::types::AuditEvent::legacy(
            "agent_deletion_admitted",
            serde_json::json!({
                "agent_id":agent_id,"incarnation":identity.incarnation,"revision":identity.revision,
                "expected_revision":job.expected_identity_revision,"deletion_id":job.deletion_id,
                "mode":job.mode,"requested_by":job.requested_by,"force":job.force_delete_audit.is_some()
            }),
        ),
    )?;
    Ok(())
}

/// A caller-visible state conflict while resolving a stopped deletion.
///
/// Abandonment is only admitted while the identity is `Deleting` and its job is
/// `needs_attention`. Losing that precondition between the caller's read and
/// the write is a typed conflict (409), never an infrastructure failure, so the
/// HTTP layer can distinguish it from a real server fault.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub(crate) enum AgentDeletionAbandonConflict {
    #[error("agent {agent_id} not found")]
    IdentityNotFound { agent_id: String },
    #[error(
        "agent {agent_id} is not being deleted (status {status:?}); only a stopped deletion can be resolved"
    )]
    NotDeleting {
        agent_id: String,
        status: AgentRegistryStatus,
    },
    #[error("agent {agent_id} has no deletion job to abandon")]
    NoDeletionJob { agent_id: String },
    #[error(
        "deletion job {deletion_id} for {agent_id} cannot be abandoned from status {status:?}; only needs_attention jobs are resolvable"
    )]
    JobNotAbandonable {
        agent_id: String,
        deletion_id: String,
        status: AgentDeletionStatus,
    },
    #[error(
        "deletion job {deletion_id} for {agent_id} has already crossed the irreversible cleanup boundary at phase {phase:?}; it cannot be abandoned and the identity cannot return to Active — resolve the remaining cleanup or use the repair/reconcile path"
    )]
    IrreversibleCleanupStarted {
        agent_id: String,
        deletion_id: String,
        phase: AgentDeletionPhase,
    },
}

pub(crate) fn agent_deletion_abandon_conflict(
    error: &anyhow::Error,
) -> Option<&AgentDeletionAbandonConflict> {
    error
        .chain()
        .find_map(|cause| cause.downcast_ref::<AgentDeletionAbandonConflict>())
}

pub(crate) const RECREATION_PROOF_REPAIR_REQUESTER: &str = "agent_create_proof_repair";

impl AgentDeletionRepository<'_> {
    pub fn latest_for_agent(&self, agent_id: &str) -> Result<Option<AgentDeletionJob>> {
        self.db.with_read(|connection| {
            connection
                .query_row(
                    "SELECT payload_json FROM agent_deletion_jobs WHERE agent_id = ?1",
                    [agent_id],
                    |row| row.get::<_, String>(0),
                )
                .optional()?
                .map(|payload| {
                    serde_json::from_str(&payload).context("decoding agent deletion job payload")
                })
                .transpose()
        })
    }

    #[allow(dead_code)]
    pub(crate) fn history_limbo_diagnostic(
        &self,
        agent_id: &str,
        runtime_present: bool,
    ) -> Result<Option<crate::types::AgentHistoryLimboDiagnostic>> {
        super::agent_deletion_repair::history_limbo_diagnostic(self.db, agent_id, runtime_present)
    }

    #[allow(dead_code)]
    pub(crate) fn detail_deletion_and_limbo_snapshot(
        &self,
        agent_id: &str,
        runtime_present: bool,
    ) -> Result<(
        Option<AgentDeletionJob>,
        Option<crate::types::AgentHistoryLimboDiagnostic>,
        Option<crate::types::AgentCanonicalRelationsProjection>,
    )> {
        self.detail_deletion_and_limbo_snapshot_with_live_executions(agent_id, runtime_present, &[])
    }

    pub(crate) fn detail_deletion_and_limbo_snapshot_with_live_executions(
        &self,
        agent_id: &str,
        runtime_present: bool,
        live_executions: &[crate::runtime::workspace::WorkspaceExecutionObservation],
    ) -> Result<(
        Option<AgentDeletionJob>,
        Option<crate::types::AgentHistoryLimboDiagnostic>,
        Option<crate::types::AgentCanonicalRelationsProjection>,
    )> {
        super::agent_deletion_repair::detail_deletion_and_limbo_snapshot_with_live_executions(
            self.db,
            agent_id,
            runtime_present,
            live_executions,
        )
    }

    #[allow(dead_code)]
    pub(crate) fn inspect_deletion_repair(
        &self,
        agent_id: &str,
        runtime_present: bool,
    ) -> Result<Option<crate::types::AgentDeletionRepairResponse>> {
        self.inspect_deletion_repair_with_live_executions(agent_id, runtime_present, &[])
    }

    pub(crate) fn inspect_deletion_repair_with_live_executions(
        &self,
        agent_id: &str,
        runtime_present: bool,
        live_executions: &[crate::runtime::workspace::WorkspaceExecutionObservation],
    ) -> Result<Option<crate::types::AgentDeletionRepairResponse>> {
        super::agent_deletion_repair::inspect_deletion_repair_with_live_executions(
            self.db,
            agent_id,
            runtime_present,
            live_executions,
        )
    }

    #[allow(dead_code)]
    pub(crate) fn apply_deletion_repair(
        &self,
        agent_id: &str,
        operator: &str,
        runtime_present: bool,
        request: &crate::types::AgentDeletionRepairRequest,
    ) -> Result<crate::types::AgentDeletionRepairResponse> {
        self.apply_deletion_repair_with_live_executions(
            agent_id,
            operator,
            runtime_present,
            &[],
            request,
        )
    }

    pub(crate) fn apply_deletion_repair_with_live_executions(
        &self,
        agent_id: &str,
        operator: &str,
        runtime_present: bool,
        live_executions: &[crate::runtime::workspace::WorkspaceExecutionObservation],
        request: &crate::types::AgentDeletionRepairRequest,
    ) -> Result<crate::types::AgentDeletionRepairResponse> {
        super::agent_deletion_repair::apply_deletion_repair_with_live_executions(
            self.db,
            agent_id,
            operator,
            runtime_present,
            live_executions,
            request,
        )
    }

    /// Only explicit recreation can supersede a completed repair. None means
    /// the proof is current; the identity replacement still runs its full audit.
    pub(crate) fn check_recreation_cleanup(
        &self,
        tombstone: &AgentIdentityRecord,
    ) -> Result<Option<(AgentDeletionJob, bool)>> {
        let agent_id = &tombstone.agent_id;
        let result = self.db.transaction(|tx| {
            let (id, status, phase, payload): (String, String, String, String) = tx
                .query_row(
                    "SELECT deletion_id, status, phase, payload_json
                     FROM agent_deletion_jobs WHERE agent_id = ?1",
                    [agent_id],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
                )
                .context("missing or unreadable deletion job")?;
            let job: AgentDeletionJob =
                serde_json::from_str(&payload).context("unreadable deletion job")?;
            anyhow::ensure!(
                job.agent_id == *agent_id
                    && job.deletion_id == id
                    && enum_string(&job.status)? == status
                    && enum_string(&job.phase)? == phase
                    && job.created_at >= tombstone.created_at
                    && (job.mode != AgentDeletionMode::CleanupRepair
                        || job.expected_identity_revision == tombstone.revision),
                "deletion job does not match the deleted incarnation"
            );
            if job.status != AgentDeletionStatus::Completed {
                return Ok(Some((job, false)));
            }
            if !super::agent_deletion_cleanup::recreation_needs_repair_tx(tx, tombstone)? {
                return Ok(None);
            }
            // The latest job is also the durable one-shot receipt. Do not
            // spin if a completed explicit repair still cannot prove cleanup.
            anyhow::ensure!(
                job.mode != AgentDeletionMode::CleanupRepair
                    || job.requested_by != RECREATION_PROOF_REPAIR_REQUESTER,
                "private history proof still missing or incomplete after recreation repair"
            );
            tx.execute(
                "DELETE FROM agent_deletion_jobs WHERE agent_id = ?1 AND deletion_id = ?2",
                params![agent_id, id],
            )?;
            let (_, repair, created) = ensure_agent_deletion_tx(
                tx,
                &AgentDeletionRequest {
                    agent_id: agent_id.clone(),
                    admission: AgentDeletionAdmission::ExpectedRevision(tombstone.revision),
                    requested_by: RECREATION_PROOF_REPAIR_REQUESTER.to_owned(),
                    cascade_supervised_children: false,
                },
            )
            .context("could not admit recreation repair")?;
            Ok(Some((repair, created)))
        })?;
        if matches!(result, Some((_, true))) {
            self.db.evidence_cache().evict_agent(agent_id);
        }
        Ok(result)
    }

    pub fn begin(
        &self,
        agent_id: &str,
        expected_identity_revision: u64,
        requested_by: &str,
        cascade_supervised_children: bool,
    ) -> Result<(AgentIdentityRecord, AgentDeletionJob, bool)> {
        self.begin_with_archive(
            agent_id,
            expected_identity_revision,
            requested_by,
            cascade_supervised_children,
            None,
        )
    }

    pub(crate) fn begin_with_archive(
        &self,
        agent_id: &str,
        expected_identity_revision: u64,
        requested_by: &str,
        cascade_supervised_children: bool,
        archive_root: Option<&std::path::Path>,
    ) -> Result<(AgentIdentityRecord, AgentDeletionJob, bool)> {
        self.begin_with_archive_and_hook(
            agent_id,
            expected_identity_revision,
            requested_by,
            cascade_supervised_children,
            archive_root,
            || Ok(()),
        )
    }

    pub(crate) fn begin_with_archive_and_hook(
        &self,
        agent_id: &str,
        expected_identity_revision: u64,
        requested_by: &str,
        cascade_supervised_children: bool,
        archive_root: Option<&std::path::Path>,
        mut in_tx_hook: impl FnMut() -> Result<()>,
    ) -> Result<(AgentIdentityRecord, AgentDeletionJob, bool)> {
        let context = holon_storage::write_queue::RuntimeDbWriteContext::sync(
            "agent_deletion.job_transaction",
            "agent_deletion_jobs",
        )
        .with_agent_id(agent_id);
        let result = self.db.transaction_with_context(context, |tx| {
            in_tx_hook()?;
            let (identity, mut job, created) = ensure_agent_deletion_tx(
                tx,
                &AgentDeletionRequest {
                    agent_id: agent_id.to_string(),
                    admission: AgentDeletionAdmission::ExpectedRevision(expected_identity_revision),
                    requested_by: requested_by.to_string(),
                    cascade_supervised_children,
                },
            )?;
            if let Some(root) = archive_root {
                if created {
                    job.archive_path = Some(root.join(format!("{}.tar.gz", job.deletion_id)));
                    tx.execute(
                        "UPDATE agent_deletion_jobs SET payload_json = ?1
                         WHERE deletion_id = ?2",
                        params![serde_json::to_string(&job)?, job.deletion_id],
                    )?;
                } else {
                    anyhow::ensure!(
                        job.archive_path.is_some(),
                        "agent_archive_not_requested: cannot enable archival after deletion started"
                    );
                }
            }
            Ok((identity, job, created))
        })?;
        self.db.evidence_cache().evict_agent(agent_id);
        Ok(result)
    }

    pub(crate) fn begin_parent_cleanup(
        &self,
        agent_id: &str,
        parent_agent_id: &str,
        expected_incarnation: u64,
        parent_incarnation: u64,
    ) -> Result<(AgentIdentityRecord, AgentDeletionJob, bool)> {
        let result = self.db.transaction(|tx| {
            ensure_agent_deletion_tx(
                tx,
                &AgentDeletionRequest {
                    agent_id: agent_id.into(),
                    admission: AgentDeletionAdmission::SupervisingParent {
                        parent_agent_id: parent_agent_id.into(),
                        expected_incarnation,
                        parent_incarnation,
                    },
                    requested_by: format!("agent:{parent_agent_id}"),
                    cascade_supervised_children: false,
                },
            )
        })?;
        self.db.evidence_cache().evict_agent(agent_id);
        Ok(result)
    }

    /// Control-plane safe cleanup admission entry (#4770 rule 1).
    pub(crate) fn begin_control_plane_cleanup(
        &self,
        agent_id: &str,
        expected_incarnation: u64,
        requested_by: &str,
    ) -> Result<(AgentIdentityRecord, AgentDeletionJob, bool)> {
        let result = self.db.transaction(|tx| {
            ensure_agent_deletion_tx(
                tx,
                &AgentDeletionRequest {
                    agent_id: agent_id.into(),
                    admission: AgentDeletionAdmission::ControlPlaneCleanup {
                        expected_incarnation,
                    },
                    requested_by: requested_by.to_string(),
                    cascade_supervised_children: false,
                },
            )
        })?;
        self.db.evidence_cache().evict_agent(agent_id);
        Ok(result)
    }

    pub(crate) fn begin_terminal_ephemeral_child(
        &self,
        agent_id: &str,
        parent_agent_id: &str,
        task_id: &str,
        requested_by: &str,
    ) -> Result<(AgentIdentityRecord, AgentDeletionJob, bool)> {
        let result = self.db.transaction(|tx| {
            ensure_agent_deletion_tx(
                tx,
                &AgentDeletionRequest {
                    agent_id: agent_id.to_string(),
                    admission: AgentDeletionAdmission::TerminalEphemeralChild {
                        parent_agent_id: parent_agent_id.to_string(),
                        task_id: task_id.to_string(),
                    },
                    requested_by: requested_by.to_string(),
                    cascade_supervised_children: false,
                },
            )
        })?;
        self.db.evidence_cache().evict_agent(agent_id);
        Ok(result)
    }

    pub fn finalize(
        &self,
        job: &AgentDeletionJob,
    ) -> Result<(AgentIdentityRecord, AgentDeletionJob)> {
        let result = self
            .db
            .transaction(|tx| finalize_deletion_job_tx(tx, job))?;
        if result.0.status == AgentRegistryStatus::Active {
            for inc in 1..result.0.incarnation {
                self.db
                    .evidence_cache()
                    .evict_scope(&result.1.agent_id, inc);
            }
        } else {
            self.db.evidence_cache().evict_agent(&result.1.agent_id);
        }
        Ok(result)
    }

    /// Persist an updated deletion job (phase advance, status change, etc.).
    pub fn update(&self, job: &AgentDeletionJob) -> Result<()> {
        self.db.transaction(|tx| {
            let payload_json = serde_json::to_string(job)?;
            let updated = tx.execute(
                "UPDATE agent_deletion_jobs
                 SET status = ?1, phase = ?2, updated_at = ?3,
                     completed_at = ?4, next_attempt_at = ?5, payload_json = ?6
                 WHERE deletion_id = ?7",
                params![
                    enum_string(&job.status)?,
                    enum_string(&job.phase)?,
                    timestamp(job.updated_at),
                    job.completed_at.map(timestamp),
                    job.next_attempt_at.map(timestamp),
                    payload_json,
                    job.deletion_id,
                ],
            )?;
            if updated == 0 {
                return Err(anyhow!(
                    "deletion job {} not found for update",
                    job.deletion_id
                ));
            }
            sync_force_delete_audit_job_state_tx(tx, job)?;
            Ok(())
        })
    }

    /// Operator-scoped explicit abandonment of a stopped deletion job.
    ///
    /// The identity returns to `Active` with a bumped revision and the job
    /// moves to the `Abandoned` terminal state, recording the cleanup scope
    /// that could not be completed. The terminal row is replaced by a fresh
    /// job on the next delete, so the unique per-agent row never blocks
    /// re-admission.
    pub fn abandon(
        &self,
        agent_id: &str,
        requested_by: &str,
    ) -> Result<(
        AgentIdentityRecord,
        AgentDeletionJob,
        AgentDeletionAbandonCleanup,
    )> {
        self.db.transaction(|tx| {
            let identity_payload = tx
                .query_row(
                    "SELECT payload_json FROM agent_identities WHERE agent_id = ?1",
                    [agent_id],
                    |row| row.get::<_, String>(0),
                )
                .optional()?
                .ok_or_else(|| AgentDeletionAbandonConflict::IdentityNotFound {
                    agent_id: agent_id.to_string(),
                })?;
            let mut identity = decode_agent_identity_payload(&identity_payload)?;
            if identity.status != AgentRegistryStatus::Deleting {
                return Err(AgentDeletionAbandonConflict::NotDeleting {
                    agent_id: agent_id.to_string(),
                    status: identity.status,
                }
                .into());
            }
            let job_payload = tx
                .query_row(
                    "SELECT payload_json FROM agent_deletion_jobs WHERE agent_id = ?1",
                    [agent_id],
                    |row| row.get::<_, String>(0),
                )
                .optional()?
                .ok_or_else(|| AgentDeletionAbandonConflict::NoDeletionJob {
                    agent_id: agent_id.to_string(),
                })?;
            let mut job: AgentDeletionJob = serde_json::from_str(&job_payload)
                .context("decoding deletion job for abandonment")?;
            if !matches!(
                job.status,
                AgentDeletionStatus::NeedsAttention | AgentDeletionStatus::Quarantined
            ) {
                return Err(AgentDeletionAbandonConflict::JobNotAbandonable {
                    agent_id: agent_id.to_string(),
                    deletion_id: job.deletion_id.clone(),
                    status: job.status,
                }
                .into());
            }
            // Once the irreversible cleanup boundary (the Index phase purge) is
            // reached, the agent's private history and its `agents` projection
            // are gone or being erased. Returning the identity to `Active` here
            // would fabricate an `Active` identity whose private state no
            // longer exists (#5636), so refuse instead and let the operator
            // continue cleanup or use the repair/reconcile path.
            let crossed_irreversible_boundary = job.phase > AgentDeletionPhase::Index
                || super::agent_deletion_cleanup::private_history_cleanup_started_tx(tx, agent_id)?;
            if crossed_irreversible_boundary {
                return Err(AgentDeletionAbandonConflict::IrreversibleCleanupStarted {
                    agent_id: agent_id.to_string(),
                    deletion_id: job.deletion_id.clone(),
                    phase: job.phase,
                }
                .into());
            }

            let completed_phases = AgentDeletionPhase::ALL
                .iter()
                .copied()
                .take_while(|phase| *phase < job.phase)
                .collect::<Vec<_>>();
            let private_history_cleared =
                super::agent_deletion_cleanup::assert_private_history_cleared_tx(tx, agent_id)
                    .is_ok();
            let retained_lineage_children = count_retained_lineage_children_tx(tx, agent_id)?;
            let home_cleanup_completed = completed_phases.contains(&AgentDeletionPhase::Home);
            let cleanup = AgentDeletionAbandonCleanup {
                completed_phases,
                private_history_cleared,
                retained_lineage_children,
                residual_artifacts: !home_cleanup_completed
                    || !private_history_cleared
                    || retained_lineage_children > 0,
            };

            let now = std::cmp::max(
                Utc::now(),
                std::cmp::max(identity.updated_at, job.updated_at)
                    + chrono::Duration::nanoseconds(1),
            );
            job.status = AgentDeletionStatus::Abandoned;
            job.required_input = None;
            job.next_attempt_at = None;
            job.completed_at = Some(now);
            job.updated_at = now;
            job.abandon_cleanup = Some(cleanup.clone());
            let payload_json = serde_json::to_string(&job)?;
            let updated = tx.execute(
                "UPDATE agent_deletion_jobs
                 SET status = ?1, phase = ?2, updated_at = ?3,
                     completed_at = ?4, next_attempt_at = NULL, payload_json = ?5
                 WHERE deletion_id = ?6 AND agent_id = ?7",
                params![
                    enum_string(&job.status)?,
                    enum_string(&job.phase)?,
                    timestamp(job.updated_at),
                    job.completed_at.map(timestamp),
                    payload_json,
                    job.deletion_id,
                    job.agent_id,
                ],
            )?;
            anyhow::ensure!(
                updated == 1,
                "deletion job {} not found for abandonment",
                job.deletion_id
            );
            super::agent_deletion_cleanup::conflict_resolution::record_force_delete_recovery_decision_tx(
                tx,
                &job.deletion_id,
                &job,
                crate::types::ForceDeleteRecoveryDecisionSummary {
                    decision: "abandon".into(),
                    operator: requested_by.to_owned(),
                    decided_at: now,
                    execution_root_id: None,
                },
            )?;
            super::agent_deletion_cleanup::handoff::sync_handoff_identity_state_tx(tx, &job)?;

            identity.status = AgentRegistryStatus::Active;
            identity.revision = identity.revision.saturating_add(1);
            identity.updated_at = now;
            upsert_agent_identity_tx(tx, &identity)?;
            transition_supervision_state_tx(
                tx,
                agent_id,
                AgentSupervisionState::Active,
                identity.revision,
                identity.updated_at,
            )?;
            tracing::info!(
                agent_id,
                deletion_id = %job.deletion_id,
                requested_by,
                "agent deletion abandoned by explicit operator resolution"
            );
            Ok((identity, job, cleanup))
        })
    }

    /// Job progress has its own authority. Requeue only the exact Running
    /// checkpoint; a metadata ACK may already have completed or advanced it.
    pub(crate) fn requeue_metadata_pending(
        &self,
        expected: &AgentDeletionJob,
        error: &str,
        now: DateTime<Utc>,
        next_attempt_at: DateTime<Utc>,
    ) -> Result<bool> {
        anyhow::ensure!(
            expected.status == AgentDeletionStatus::Running,
            "metadata recovery requires a Running deletion checkpoint"
        );
        let expected_payload = serde_json::to_string(expected)?;
        let mut retry = expected.clone();
        retry.status = AgentDeletionStatus::RetryableFailed;
        retry.last_error = Some(error.to_string());
        retry.updated_at =
            std::cmp::max(now, expected.updated_at + chrono::Duration::nanoseconds(1));
        retry.next_attempt_at = Some(next_attempt_at);
        let retry_payload = serde_json::to_string(&retry)?;
        self.db.transaction(|tx| {
            let changed = tx.execute(
                "UPDATE agent_deletion_jobs
                 SET status = 'retryable_failed', updated_at = ?1,
                     next_attempt_at = ?2, payload_json = ?3
                 WHERE deletion_id = ?4 AND agent_id = ?5
                   AND status = 'running' AND phase = ?6
                   AND updated_at = ?7 AND payload_json = ?8",
                params![
                    timestamp(retry.updated_at),
                    timestamp(next_attempt_at),
                    retry_payload,
                    expected.deletion_id,
                    expected.agent_id,
                    enum_string(&expected.phase)?,
                    timestamp(expected.updated_at),
                    expected_payload
                ],
            )?;
            if changed == 1 {
                sync_force_delete_audit_job_state_tx(tx, &retry)?;
            }
            Ok(changed == 1)
        })
    }

    /// Park an exhausted metadata-pending checkpoint in `needs_attention`
    /// with the same CAS guard as [`Self::requeue_metadata_pending`]: only
    /// the exact Running checkpoint may be parked, so a Finalize
    /// acknowledgment that already completed or advanced the job is never
    /// overwritten (#4711). Returns false when the guard did not match.
    pub(crate) fn park_metadata_pending_exhausted(
        &self,
        expected: &AgentDeletionJob,
        error: &str,
        now: DateTime<Utc>,
    ) -> Result<bool> {
        anyhow::ensure!(
            expected.status == AgentDeletionStatus::Running,
            "metadata recovery requires a Running deletion checkpoint"
        );
        let expected_payload = serde_json::to_string(expected)?;
        let mut parked = expected.clone();
        let parked_at = std::cmp::max(now, expected.updated_at + chrono::Duration::nanoseconds(1));
        let private_history_cleanup_started = self.db.transaction(|tx| {
            super::agent_deletion_cleanup::private_history_cleanup_started_tx(
                tx,
                &expected.agent_id,
            )
        })?;
        if parked.force_delete_audit.is_some() {
            let residue_retained = match self.db.deletion_resource_counts(&expected.deletion_id) {
                Ok(Some(counts)) => Some(
                    counts.retained > 0
                        || counts.pending > 0
                        || counts.checking > 0
                        || counts.operator_required,
                ),
                _ => None,
            };
            parked.quarantine_force_delete_with_cleanup_state(
                AgentDeletionFailureKind::RetryBudgetExhausted,
                error.to_string(),
                parked_at,
                residue_retained,
                private_history_cleanup_started,
            );
        } else {
            parked.park_for_attention_with_cleanup_state(
                AgentDeletionFailureKind::RetryBudgetExhausted,
                error.to_string(),
                parked_at,
                private_history_cleanup_started,
            );
        }
        let parked_status = parked.status;
        let parked_payload = serde_json::to_string(&parked)?;
        self.db.transaction(|tx| {
            let changed = tx.execute(
                "UPDATE agent_deletion_jobs
                 SET status = ?8, updated_at = ?1,
                     next_attempt_at = NULL, payload_json = ?2
                 WHERE deletion_id = ?3 AND agent_id = ?4
                   AND status = 'running' AND phase = ?5
                   AND updated_at = ?6 AND payload_json = ?7",
                params![
                    timestamp(parked.updated_at),
                    parked_payload,
                    expected.deletion_id,
                    expected.agent_id,
                    enum_string(&expected.phase)?,
                    timestamp(expected.updated_at),
                    expected_payload,
                    enum_string(&parked_status)?,
                ],
            )?;
            if changed == 1 {
                sync_force_delete_audit_job_state_tx(tx, &parked)?;
            }
            Ok(changed == 1)
        })
    }

    /// Atomically claim one due job for the process-local coordinator.
    pub fn claim_due(&self, job: &AgentDeletionJob, now: DateTime<Utc>) -> Result<bool> {
        self.db.transaction(|tx| {
            let payload_json = serde_json::to_string(job)?;
            let updated = tx.execute(
                "UPDATE agent_deletion_jobs
                 SET status = ?1, phase = ?2, updated_at = ?3,
                     completed_at = ?4, next_attempt_at = ?5, payload_json = ?6
                 WHERE deletion_id = ?7
                   AND (
                       status = 'pending'
                       OR (
                           status = 'retryable_failed'
                           AND (next_attempt_at IS NULL OR next_attempt_at <= ?8)
                       )
                   )",
                params![
                    enum_string(&job.status)?,
                    enum_string(&job.phase)?,
                    timestamp(job.updated_at),
                    job.completed_at.map(timestamp),
                    job.next_attempt_at.map(timestamp),
                    payload_json,
                    job.deletion_id,
                    timestamp(now),
                ],
            )?;
            if updated == 1 {
                sync_force_delete_audit_job_state_tx(tx, job)?;
            }
            Ok(updated == 1)
        })
    }

    /// Find pending jobs and retries whose persisted deadline has elapsed.
    pub fn due_jobs(&self, now: DateTime<Utc>, limit: usize) -> Result<Vec<AgentDeletionJob>> {
        self.db.with_read(|connection| {
            let mut stmt = connection.prepare(
                "SELECT payload_json FROM agent_deletion_jobs
             WHERE status = 'pending'
                OR (
                    status = 'retryable_failed'
                    AND (next_attempt_at IS NULL OR next_attempt_at <= ?1)
                )
             ORDER BY COALESCE(next_attempt_at, created_at) ASC, created_at ASC
             LIMIT ?2",
            )?;
            let rows = stmt.query_map(
                params![timestamp(now), i64::try_from(limit).unwrap_or(i64::MAX)],
                |row| row.get::<_, String>(0),
            )?;
            rows.map(|row| {
                serde_json::from_str(&row?).context("decoding agent deletion job payload")
            })
            .collect()
        })
    }

    /// Deletion jobs parked in `needs_attention`, newest update first, for
    /// operator triage surfaces (#4711).
    pub fn needs_attention_jobs(&self) -> Result<Vec<AgentDeletionJob>> {
        self.db.with_read(|connection| {
            let mut statement = connection.prepare(
                "SELECT payload_json FROM agent_deletion_jobs
                 WHERE status IN ('needs_attention', 'quarantined')
                 ORDER BY updated_at DESC, created_at ASC, deletion_id ASC",
            )?;
            let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
            rows.map(|row| {
                serde_json::from_str(&row?).context("decoding agent deletion job payload")
            })
            .collect()
        })
    }

    /// Count of deletion jobs currently parked in `needs_attention`.
    pub fn count_needs_attention(&self) -> Result<usize> {
        self.db.with_read(|connection| {
            let count: i64 = connection.query_row(
                "SELECT COUNT(*) FROM agent_deletion_jobs
                 WHERE status IN ('needs_attention', 'quarantined')",
                [],
                |row| row.get(0),
            )?;
            Ok(usize::try_from(count).unwrap_or(usize::MAX))
        })
    }

    pub fn earliest_retry_at(&self) -> Result<Option<DateTime<Utc>>> {
        self.db.with_read(|connection| {
            let value = connection.query_row(
                "SELECT MIN(next_attempt_at)
             FROM agent_deletion_jobs
             WHERE status = 'retryable_failed' AND next_attempt_at IS NOT NULL",
                [],
                |row| row.get::<_, Option<String>>(0),
            )?;
            value
                .map(|value| parse_timestamp(&value).context("parsing deletion retry deadline"))
                .transpose()
        })
    }

    /// Recover jobs whose process-local owner disappeared before completion.
    pub fn recover_running_jobs(&self, now: DateTime<Utc>) -> Result<usize> {
        self.db.transaction(|tx| {
            let payloads = {
                let mut stmt = tx.prepare(
                    "SELECT payload_json FROM agent_deletion_jobs WHERE status = 'running'",
                )?;
                let payloads = stmt
                    .query_map([], |row| row.get::<_, String>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                payloads
            };
            let mut recovered = 0;
            for payload in payloads {
                let mut job: AgentDeletionJob = serde_json::from_str(&payload)
                    .context("decoding running deletion job for recovery")?;
                job.status = AgentDeletionStatus::RetryableFailed;
                job.next_attempt_at = Some(now);
                job.updated_at =
                    std::cmp::max(now, job.updated_at + chrono::Duration::nanoseconds(1));
                let payload_json = serde_json::to_string(&job)?;
                recovered += tx.execute(
                    "UPDATE agent_deletion_jobs
                     SET status = ?1, updated_at = ?2, next_attempt_at = ?3, payload_json = ?4
                     WHERE deletion_id = ?5 AND status = 'running'",
                    params![
                        enum_string(&job.status)?,
                        timestamp(job.updated_at),
                        job.next_attempt_at.map(timestamp),
                        payload_json,
                        job.deletion_id,
                    ],
                )?;
                super::agent_deletion_cleanup::handoff::sync_handoff_identity_state_tx(tx, &job)?;
            }
            Ok(recovered)
        })
    }

    /// Read a durable deletion record by `deletion_id` (#5575).
    ///
    /// Survives AgentHome removal, runtime-history retention GC, and same-ID
    /// reincarnation (falls back to `agent_force_delete_audits` even after
    /// `agent_deletion_jobs` has been replaced by a later incarnation).
    pub fn record_by_deletion_id(
        &self,
        deletion_id: &str,
    ) -> Result<Option<crate::types::AgentDeletionRecordView>> {
        self.db.with_read(|connection| {
            let mut current_job = connection
                .query_row(
                    "SELECT payload_json FROM agent_deletion_jobs WHERE deletion_id = ?1",
                    [deletion_id],
                    |row| row.get::<_, String>(0),
                )
                .optional()?
                .map(|raw| {
                    serde_json::from_str::<AgentDeletionJob>(&raw)
                        .context("decoding agent deletion job payload")
                })
                .transpose()?;
            if let Some(job) = current_job.as_mut() {
                super::agent_deletion_cleanup::conflict_resolution::enrich_deletion_job_diagnostics_on(
                    connection, job,
                );
            }
            let audit_row: Option<(
                String,
                u64,
                String,
                String,
                String,
                Option<String>,
                String,
            )> = connection
                .query_row(
                    "SELECT agent_id, incarnation, audit_json, job_status, job_phase, completed_at, recovery_decisions_json
                     FROM agent_force_delete_audits
                     WHERE deletion_id = ?1",
                    [deletion_id],
                    |row| {
                        Ok((
                            row.get(0)?,
                            row.get(1)?,
                            row.get(2)?,
                            row.get(3)?,
                            row.get(4)?,
                            row.get(5)?,
                            row.get(6)?,
                        ))
                    },
                )
                .optional()?;

            let handoff_row: Option<(
                String,
                u64,
                u32,
                Option<String>,
                Option<String>,
                Option<String>,
                Option<String>,
                Option<String>,
                Option<u32>,
                Option<String>,
                Option<String>,
                Option<String>,
            )> = connection
                .query_row(
                    "SELECT agent_id, incarnation, policy_version, handed_off_at, completed_at,
                            identity_status, identity_phase, identity_blocker,
                            previous_policy_version, migrated_at, migrated_by, migration_reason
                     FROM deletion_handoffs
                     WHERE deletion_id = ?1",
                    [deletion_id],
                    |row| {
                        Ok((
                            row.get(0)?,
                            row.get(1)?,
                            row.get(2)?,
                            row.get(3)?,
                            row.get(4)?,
                            row.get(5)?,
                            row.get(6)?,
                            row.get(7)?,
                            row.get(8)?,
                            row.get(9)?,
                            row.get(10)?,
                            row.get(11)?,
                        ))
                    },
                )
                .optional()?;

            if current_job.is_none() && audit_row.is_none() && handoff_row.is_none() {
                return Ok(None);
            }

            let (
                handoff_policy_version,
                handoff_handed_off_at,
                handoff_identity_blocker,
                handoff_policy_migration,
            ) = if let Some((
                _,
                _,
                policy_version,
                handed_off_at,
                _,
                _,
                _,
                identity_blocker,
                prev_version,
                migrated_at,
                migrated_by,
                migration_reason,
            )) = &handoff_row
            {
                let handed_off = handed_off_at
                    .as_deref()
                    .map(parse_timestamp)
                    .transpose()?;
                let migration = match (prev_version, migrated_at, migrated_by, migration_reason) {
                    (Some(from), Some(at), Some(by), Some(reason)) => {
                        Some(crate::types::DeletionPolicyMigrationSummary {
                            from_policy_version: *from,
                            to_policy_version: *policy_version,
                            migrated_at: parse_timestamp(at)?,
                            migrated_by: by.clone(),
                            reason: reason.clone(),
                        })
                    }
                    _ => None,
                };
                (
                    Some(*policy_version),
                    handed_off,
                    identity_blocker.clone(),
                    migration,
                )
            } else {
                (None, None, None, None)
            };

            let (
                agent_id,
                incarnation,
                status,
                phase,
                completed_at,
                force_delete_audit,
                recovery_decisions,
            ) = if let Some((
                audit_agent_id,
                audit_incarnation,
                audit_json,
                job_status_str,
                job_phase_str,
                audit_completed_at,
                decisions_json,
            )) = audit_row
            {
                let audit: crate::types::AgentForceDeleteAudit =
                    serde_json::from_str(&audit_json)
                        .context("decoding durable force-delete audit")?;
                let decisions: Vec<crate::types::ForceDeleteRecoveryDecisionSummary> =
                    serde_json::from_str(&decisions_json)
                        .context("decoding force-delete recovery decisions")?;
                if let Some(job) = &current_job {
                    (
                        job.agent_id.clone(),
                        audit_incarnation,
                        job.status,
                        job.phase,
                        job.completed_at,
                        Some(audit),
                        decisions,
                    )
                } else {
                    let status: AgentDeletionStatus =
                        serde_json::from_value(serde_json::Value::String(job_status_str))
                            .context("decoding force-delete audit job status")?;
                    let phase: AgentDeletionPhase =
                        serde_json::from_value(serde_json::Value::String(job_phase_str))
                            .context("decoding force-delete audit job phase")?;
                    let completed_at = audit_completed_at
                        .map(|ts| parse_timestamp(&ts))
                        .transpose()?;
                    (
                        audit_agent_id,
                        audit_incarnation,
                        status,
                        phase,
                        completed_at,
                        Some(audit),
                        decisions,
                    )
                }
            } else if let Some(job) = &current_job {
                let incarnation: u64 = handoff_row
                    .as_ref()
                    .map(|row| row.1)
                    .or_else(|| {
                        connection
                            .query_row(
                                "SELECT COALESCE(json_extract(payload_json, '$.incarnation'), 1)
                                 FROM agent_identities WHERE agent_id = ?1",
                                [&job.agent_id],
                                |row| row.get(0),
                            )
                            .optional()
                            .ok()
                            .flatten()
                    })
                    .unwrap_or(1);
                (
                    job.agent_id.clone(),
                    incarnation,
                    job.status,
                    job.phase,
                    job.completed_at,
                    job.force_delete_audit.clone(),
                    Vec::new(),
                )
            } else {
                // Durable fallback via `deletion_handoffs` after `agent_deletion_jobs`
                // has been replaced by a later same-ID incarnation (#5602).
                let (
                    h_agent_id,
                    h_incarnation,
                    _,
                    _,
                    h_completed_at,
                    h_status,
                    h_phase,
                    _,
                    _,
                    _,
                    _,
                    _,
                ) = handoff_row.as_ref().expect("checked non-none");
                let completed_at = h_completed_at
                    .as_deref()
                    .map(parse_timestamp)
                    .transpose()?;
                let status = if let Some(raw_status) = h_status.as_deref() {
                    serde_json::from_value(serde_json::Value::String(raw_status.to_owned()))
                        .unwrap_or(if completed_at.is_some() {
                            AgentDeletionStatus::Completed
                        } else {
                            AgentDeletionStatus::Pending
                        })
                } else if completed_at.is_some() {
                    AgentDeletionStatus::Completed
                } else {
                    AgentDeletionStatus::Pending
                };
                let phase = if let Some(raw_phase) = h_phase.as_deref() {
                    serde_json::from_value(serde_json::Value::String(raw_phase.to_owned()))
                        .unwrap_or(if completed_at.is_some() {
                            AgentDeletionPhase::Finalize
                        } else {
                            AgentDeletionPhase::Workspace
                        })
                } else if completed_at.is_some() {
                    AgentDeletionPhase::Finalize
                } else {
                    AgentDeletionPhase::Workspace
                };
                (
                    h_agent_id.clone(),
                    *h_incarnation,
                    status,
                    phase,
                    completed_at,
                    None,
                    Vec::new(),
                )
            };

            let identity_blocker = current_job
                .as_ref()
                .and_then(|job| job.last_error.clone())
                .or(handoff_identity_blocker);

            Ok(Some(crate::types::AgentDeletionRecordView {
                deletion_id: deletion_id.to_owned(),
                agent_id,
                incarnation,
                status,
                phase,
                completed_at,
                job: current_job,
                force_delete_audit,
                recovery_decisions,
                resources: None,
                policy_version: handoff_policy_version,
                handed_off_at: handoff_handed_off_at,
                identity_blocker,
                policy_migration: handoff_policy_migration,
            }))
        })
    }
}

pub(crate) fn sync_force_delete_audit_job_state_tx(
    tx: &Transaction<'_>,
    job: &AgentDeletionJob,
) -> Result<()> {
    tx.execute(
        "UPDATE agent_force_delete_audits
         SET job_status = ?1, job_phase = ?2, completed_at = ?3
         WHERE deletion_id = ?4",
        params![
            enum_string(&job.status)?,
            enum_string(&job.phase)?,
            job.completed_at.map(timestamp),
            job.deletion_id,
        ],
    )?;
    super::agent_deletion_cleanup::handoff::sync_handoff_identity_state_tx(tx, job)?;
    Ok(())
}

impl WorkItemDelegationRepository<'_> {
    pub fn upsert(&self, record: &WorkItemDelegationRecord) -> Result<()> {
        self.db
            .transaction(|tx| upsert_work_item_delegation_tx(tx, record))
    }

    pub fn latest_all(&self) -> Result<Vec<WorkItemDelegationRecord>> {
        self.db.with_read(|connection| {
            let mut statement = connection.prepare(
                "SELECT payload_json
             FROM work_item_delegations
             ORDER BY updated_at DESC, created_at DESC, delegation_id ASC",
            )?;
            let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
            let mut records: Vec<_> = rows
                .map(|row| decode_work_item_delegation_payload(&row?))
                .collect::<Result<_>>()?;
            records.reverse();
            Ok(records)
        })
    }

    pub fn recent(&self, limit: usize) -> Result<Vec<WorkItemDelegationRecord>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        self.db.with_read(|connection| {
            let mut statement = connection.prepare(
                "SELECT payload_json
             FROM work_item_delegations
             ORDER BY updated_at DESC, created_at DESC, delegation_id ASC
             LIMIT ?1",
            )?;
            let rows = statement.query_map([limit], |row| row.get::<_, String>(0))?;
            let mut records: Vec<_> = rows
                .map(|row| decode_work_item_delegation_payload(&row?))
                .collect::<Result<_>>()?;
            records.reverse();
            Ok(records)
        })
    }

    pub fn recent_for_agent(
        &self,
        agent_id: &str,
        limit: usize,
    ) -> Result<Vec<WorkItemDelegationRecord>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        self.db.with_read(|connection| {
            let mut statement = connection.prepare(
                "SELECT payload_json
             FROM work_item_delegations
             WHERE parent_agent_id = ?1 OR child_agent_id = ?1
             ORDER BY updated_at DESC, created_at DESC, delegation_id ASC
             LIMIT ?2",
            )?;
            let rows =
                statement.query_map(params![agent_id, limit], |row| row.get::<_, String>(0))?;
            let mut records: Vec<_> = rows
                .map(|row| decode_work_item_delegation_payload(&row?))
                .collect::<Result<_>>()?;
            records.reverse();
            Ok(records)
        })
    }

    pub fn latest_for_child(
        &self,
        child_agent_id: &str,
    ) -> Result<Option<WorkItemDelegationRecord>> {
        self.db.with_read(|connection| {
            connection
                .query_row(
                    "SELECT payload_json
                 FROM work_item_delegations
                 WHERE child_agent_id = ?1
                 ORDER BY updated_at DESC, created_at DESC, delegation_id ASC
                 LIMIT 1",
                    [child_agent_id],
                    |row| row.get::<_, String>(0),
                )
                .optional()?
                .map(|payload| decode_work_item_delegation_payload(&payload))
                .transpose()
        })
    }
}

impl WorkItemContinuationRepository<'_> {
    pub fn upsert(&self, record: &WorkItemContinuationFrame) -> Result<()> {
        self.db.transaction(|tx| {
            upsert_work_item_continuation_tx(tx, record)?;
            Ok(())
        })
    }

    pub fn recent(&self, limit: usize) -> Result<Vec<WorkItemContinuationFrame>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        self.db.with_read(|connection| {
            let mut statement = connection.prepare(
                "SELECT payload_json
             FROM work_item_continuations
             ORDER BY updated_at DESC, created_at DESC, continuation_id ASC
             LIMIT ?1",
            )?;
            let rows = statement.query_map([limit], |row| row.get::<_, String>(0))?;
            let mut records: Vec<_> = rows
                .map(|row| decode_work_item_continuation_payload(&row?))
                .collect::<Result<_>>()?;
            records.reverse();
            Ok(records)
        })
    }

    pub fn recent_for_agent(
        &self,
        agent_id: &str,
        limit: usize,
    ) -> Result<Vec<WorkItemContinuationFrame>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        self.db.with_read(|connection| {
            let mut statement = connection.prepare(
                "SELECT payload_json
             FROM work_item_continuations
             WHERE agent_id = ?1
             ORDER BY updated_at DESC, created_at DESC, continuation_id ASC
             LIMIT ?2",
            )?;
            let rows =
                statement.query_map(params![agent_id, limit], |row| row.get::<_, String>(0))?;
            let mut records: Vec<_> = rows
                .map(|row| decode_work_item_continuation_payload(&row?))
                .collect::<Result<_>>()?;
            records.reverse();
            Ok(records)
        })
    }

    pub fn active_for_agent(&self, agent_id: &str) -> Result<Vec<WorkItemContinuationFrame>> {
        self.db
            .with_read(|connection| context_active_continuations_on(connection, agent_id))
    }

    pub fn latest_all(&self) -> Result<Vec<WorkItemContinuationFrame>> {
        self.db.with_read(|connection| {
            let mut statement = connection.prepare(
                "SELECT payload_json
             FROM work_item_continuations
             ORDER BY updated_at DESC, created_at DESC, continuation_id ASC",
            )?;
            let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
            let mut records: Vec<_> = rows
                .map(|row| decode_work_item_continuation_payload(&row?))
                .collect::<Result<_>>()?;
            records.reverse();
            Ok(records)
        })
    }
}

impl ContextEpisodeRepository<'_> {
    pub fn by_id(
        &self,
        agent_id: Option<&str>,
        episode_id: &str,
    ) -> Result<Option<ContextEpisodeRecord>> {
        self.db
            .with_read(|connection| context_episode_by_id_on(&connection, agent_id, episode_id))
    }

    pub fn upsert(&self, record: &ContextEpisodeRecord) -> Result<()> {
        self.db
            .transaction(|tx| upsert_context_episode_tx(tx, record))
    }

    pub fn upsert_with_index_changes(
        &self,
        record: &ContextEpisodeRecord,
        changes: &[RuntimeIndexChange],
    ) -> Result<()> {
        self.db.transaction(|tx| {
            upsert_context_episode_tx(tx, record)?;
            insert_runtime_index_changes_tx(tx, changes)
        })
    }

    pub fn recent(&self, limit: usize) -> Result<Vec<ContextEpisodeRecord>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        self.db.with_read(|connection| {
            let mut statement = connection.prepare(
                "SELECT payload_json
             FROM context_episode_anchors
             ORDER BY ended_at DESC, started_at DESC, episode_id ASC
             LIMIT ?1",
            )?;
            let rows = statement.query_map([limit], |row| row.get::<_, String>(0))?;
            let mut records: Vec<_> = rows
                .map(|row| decode_context_episode_payload(&row?))
                .collect::<Result<_>>()?;
            records.reverse();
            Ok(records)
        })
    }

    pub fn recent_for_agent(
        &self,
        agent_id: &str,
        limit: usize,
    ) -> Result<Vec<ContextEpisodeRecord>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        self.db.with_read(|connection| {
            let mut statement = connection.prepare(
                "SELECT payload_json
             FROM context_episode_anchors
             WHERE agent_id = ?1
             ORDER BY ended_at DESC, started_at DESC, episode_id ASC
             LIMIT ?2",
            )?;
            let rows =
                statement.query_map(params![agent_id, limit], |row| row.get::<_, String>(0))?;
            let mut records: Vec<_> = rows
                .map(|row| decode_context_episode_payload(&row?))
                .collect::<Result<_>>()?;
            records.reverse();
            Ok(records)
        })
    }
}

impl ExternalTriggerRepository<'_> {
    pub fn upsert(&self, record: &ExternalTriggerRecord) -> Result<()> {
        self.db
            .transaction(|tx| upsert_external_trigger_tx(tx, record))
    }

    pub fn ensure_default_for_agent(
        &self,
        agent_id: &str,
        delivery_mode: CallbackDeliveryMode,
        now: DateTime<Utc>,
        external_trigger_id: String,
        token: String,
    ) -> Result<(ExternalTriggerRecord, Option<ExternalTriggerRecord>, bool)> {
        self.db.transaction(|tx| {
            ensure_default_external_trigger_tx(
                tx,
                agent_id,
                delivery_mode.clone(),
                now,
                &external_trigger_id,
                &token,
                &mut BTreeSet::new(),
            )
        })
    }

    pub fn reset_default_for_agent(
        &self,
        agent_id: &str,
        delivery_mode: CallbackDeliveryMode,
        now: DateTime<Utc>,
        external_trigger_id: String,
        token: String,
    ) -> Result<(ExternalTriggerRecord, Option<ExternalTriggerRecord>)> {
        self.db.transaction(|tx| {
            reset_default_external_trigger_tx(
                tx,
                agent_id,
                delivery_mode.clone(),
                now,
                &external_trigger_id,
                &token,
                &mut BTreeSet::new(),
            )
        })
    }

    pub fn latest(&self, external_trigger_id: &str) -> Result<Option<ExternalTriggerRecord>> {
        self.db.with_read(|connection| {
            external_trigger_on(
                &connection,
                "SELECT payload_json FROM external_triggers WHERE external_trigger_id = ?1",
                [external_trigger_id],
            )
        })
    }

    /// Agent-scoped single-record lookup for the control reveal endpoint. A
    /// trigger that exists under a different agent is absent here, so the
    /// caller can answer 404 without disclosing cross-agent existence.
    pub fn for_agent_and_id(
        &self,
        agent_id: &str,
        external_trigger_id: &str,
    ) -> Result<Option<ExternalTriggerRecord>> {
        self.db.with_read(|connection| {
            external_trigger_on(
                &connection,
                "SELECT payload_json
                 FROM external_triggers
                 WHERE external_trigger_id = ?1 AND target_agent_id = ?2",
                params![external_trigger_id, agent_id],
            )
        })
    }

    pub fn latest_for_agent(&self, agent_id: &str) -> Result<Vec<ExternalTriggerRecord>> {
        self.db
            .with_read(|connection| context_external_triggers_on(connection, agent_id))
    }

    pub fn latest_for_agent_limit(
        &self,
        agent_id: &str,
        limit: usize,
    ) -> Result<Vec<ExternalTriggerRecord>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        self.db.with_read(|connection| {
            holon_storage::external_trigger::recent_external_triggers_on(
                connection, agent_id, limit,
            )
        })
    }

    /// Read-only diagnostic page for the control surface: retained
    /// active/revoked records for one agent, newest first, with an optional
    /// 16-hex token-fingerprint filter and an exclusive keyset cursor on
    /// (created_at DESC, external_trigger_id DESC). Returns the raw created_at
    /// column value with each record so the next cursor stays byte-identical
    /// to the stored ordering key.
    pub fn retained_page_for_agent(
        &self,
        agent_id: &str,
        fingerprint: Option<&str>,
        before: Option<(&str, &str)>,
        limit: usize,
    ) -> Result<Vec<(ExternalTriggerRecord, String)>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let mut sql = String::from(
            "SELECT payload_json, created_at
             FROM external_triggers
             WHERE target_agent_id = ?1",
        );
        let mut bindings: Vec<&str> = Vec::with_capacity(4);
        bindings.push(agent_id);
        let mut next_param = 2usize;
        if let Some(fingerprint) = fingerprint {
            sql.push_str(&format!(" AND substr(token_hash, 1, 16) = ?{next_param}"));
            bindings.push(fingerprint);
            next_param += 1;
        }
        if let Some((created_at, external_trigger_id)) = before {
            sql.push_str(&format!(
                " AND (created_at < ?{next_param} OR (created_at = ?{next_param} AND external_trigger_id < ?{}))",
                next_param + 1
            ));
            bindings.push(created_at);
            bindings.push(external_trigger_id);
            next_param += 2;
        }
        let _ = next_param;
        sql.push_str(&format!(
            " ORDER BY created_at DESC, external_trigger_id DESC LIMIT {limit}"
        ));
        self.db.with_read(|connection| {
            let mut statement = connection.prepare(&sql)?;
            let mut rows = statement.query(params_from_iter(bindings.iter().copied()))?;
            let mut page: Vec<(ExternalTriggerRecord, String)> = Vec::new();
            while let Some(row) = rows.next()? {
                if page.len() == page.capacity() {
                    let additional = page.capacity().max(4);
                    page.try_reserve_exact(additional)
                        .context("trigger page slots allocation")?;
                }
                let payload = row.get_ref(0)?.as_str()?;
                let created_at = row.get_ref(1)?.as_str()?.to_string();
                page.push((decode_external_trigger_payload(payload)?, created_at));
            }
            Ok(page)
        })
    }

    pub(crate) fn active_for_agent(&self, agent_id: &str) -> Result<Vec<ExternalTriggerRecord>> {
        self.db.with_read(|connection| {
            holon_storage::external_trigger::active_external_triggers_on(connection, agent_id)
        })
    }

    pub fn active_default_for_agent(
        &self,
        agent_id: &str,
    ) -> Result<Option<ExternalTriggerRecord>> {
        self.db.with_read(|connection| {
            external_trigger_on(
                &connection,
                "SELECT payload_json
                 FROM external_triggers
                 WHERE target_agent_id = ?1 AND status = 'active'
                 ORDER BY created_at DESC, external_trigger_id ASC
                 LIMIT 1",
                [agent_id],
            )
        })
    }

    /// Legacy persistence inspection; this does not authorize runtime ingress or
    /// grant a qualified Scheduling scope. Runtime and HTTP callback admission
    /// use the bounded, owner-held token locator and original delivery fences.
    pub fn active_by_token_hash(&self, token_hash: &str) -> Result<Option<ExternalTriggerRecord>> {
        self.db.with_read(|connection| {
            external_trigger_on(
                &connection,
                "SELECT payload_json
                 FROM external_triggers
                 WHERE token_hash = ?1 AND status = 'active'
                 LIMIT 1",
                [token_hash],
            )
        })
    }

    pub fn latest_all(&self) -> Result<Vec<ExternalTriggerRecord>> {
        self.db.with_read(|connection| {
            holon_storage::external_trigger::all_external_triggers_on(connection)
        })
    }
}

impl OperatorNotificationRepository<'_> {
    pub fn insert(&self, agent_id: &str, record: &OperatorNotificationRecord) -> Result<()> {
        self.db
            .transaction(|tx| insert_operator_notification_tx(tx, agent_id, record))
    }

    pub fn read_recent_for_agent(
        &self,
        agent_id: &str,
        limit: usize,
    ) -> Result<Vec<OperatorNotificationRecord>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        self.db
            .with_read(|connection| read_operator_notifications_on(&connection, agent_id, limit))
    }
}

pub(crate) fn read_operator_notifications_on(
    connection: &rusqlite::Connection,
    agent_id: &str,
    limit: i64,
) -> Result<Vec<OperatorNotificationRecord>> {
    let mut statement = connection.prepare(
        "SELECT payload_json
             FROM operator_notifications
             WHERE agent_id = ?1
             ORDER BY created_at DESC, notification_id DESC
             LIMIT ?2",
    )?;
    let mut rows = statement.query(params![agent_id, limit])?;
    let mut records = Vec::new();
    while let Some(row) = rows.next()? {
        let payload = borrowed_sql_text(row, 0)?;
        reserve_source_vec_slot(&mut records)?;
        records.push(decode_operator_notification_payload(payload)?);
    }
    Ok(records)
}

impl OperatorTransportBindingRepository<'_> {
    pub fn upsert(&self, agent_id: &str, record: &OperatorTransportBinding) -> Result<()> {
        self.db
            .transaction(|tx| upsert_operator_transport_binding_tx(tx, agent_id, record))
    }

    pub fn latest_for_agent(&self, agent_id: &str) -> Result<Vec<OperatorTransportBinding>> {
        self.db.with_read(|connection| {
            let mut statement = connection.prepare(
                "SELECT payload_json
             FROM operator_transport_bindings
             WHERE target_agent_id = ?1
             ORDER BY created_at DESC, binding_id ASC",
            )?;
            let rows = statement.query_map([agent_id], |row| row.get::<_, String>(0))?;
            let mut records: Vec<_> = rows
                .map(|row| decode_operator_transport_binding_payload(&row?))
                .collect::<Result<_>>()?;
            records.reverse();
            Ok(records)
        })
    }

    pub fn read_recent_for_agent(
        &self,
        agent_id: &str,
        limit: usize,
    ) -> Result<Vec<OperatorTransportBinding>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        self.db.with_read(|connection| {
            let mut statement = connection.prepare(
                "SELECT payload_json
             FROM operator_transport_bindings
             WHERE target_agent_id = ?1
             ORDER BY created_at DESC, binding_id ASC
             LIMIT ?2",
            )?;
            let rows =
                statement.query_map(params![agent_id, limit], |row| row.get::<_, String>(0))?;
            rows.map(|row| decode_operator_transport_binding_payload(&row?))
                .collect()
        })
    }

    pub fn latest_all(&self) -> Result<Vec<OperatorTransportBinding>> {
        self.db.with_read(|connection| {
            let mut statement = connection.prepare(
                "SELECT payload_json
             FROM operator_transport_bindings
             ORDER BY created_at DESC, binding_id ASC",
            )?;
            let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
            let mut records: Vec<_> = rows
                .map(|row| decode_operator_transport_binding_payload(&row?))
                .collect::<Result<_>>()?;
            records.reverse();
            Ok(records)
        })
    }
}

impl OperatorDeliveryRepository<'_> {
    pub fn upsert(&self, agent_id: &str, record: &OperatorDeliveryRecord) -> Result<()> {
        self.db
            .transaction(|tx| upsert_operator_delivery_record_tx(tx, agent_id, record))
    }

    pub fn latest_for_agent(&self, agent_id: &str) -> Result<Vec<OperatorDeliveryRecord>> {
        self.db.with_read(|connection| {
            let mut statement = connection.prepare(
                "SELECT payload_json
             FROM operator_delivery_records
             WHERE agent_id = ?1
             ORDER BY created_at DESC, delivery_intent_id DESC",
            )?;
            let rows = statement.query_map([agent_id], |row| row.get::<_, String>(0))?;
            let mut records: Vec<_> = rows
                .map(|row| decode_operator_delivery_record_payload(&row?))
                .collect::<Result<_>>()?;
            records.reverse();
            Ok(records)
        })
    }

    pub fn read_recent_for_agent(
        &self,
        agent_id: &str,
        limit: usize,
    ) -> Result<Vec<OperatorDeliveryRecord>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        self.db.with_read(|connection| {
            let mut statement = connection.prepare(
                "SELECT payload_json
             FROM operator_delivery_records
             WHERE agent_id = ?1
             ORDER BY created_at DESC, delivery_intent_id DESC
             LIMIT ?2",
            )?;
            let rows =
                statement.query_map(params![agent_id, limit], |row| row.get::<_, String>(0))?;
            rows.map(|row| decode_operator_delivery_record_payload(&row?))
                .collect()
        })
    }

    pub fn latest_all(&self) -> Result<Vec<OperatorDeliveryRecord>> {
        self.db.with_read(|connection| {
            let mut statement = connection.prepare(
                "SELECT payload_json
             FROM operator_delivery_records
             ORDER BY created_at DESC, delivery_intent_id DESC",
            )?;
            let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
            let mut records: Vec<_> = rows
                .map(|row| decode_operator_delivery_record_payload(&row?))
                .collect::<Result<_>>()?;
            records.reverse();
            Ok(records)
        })
    }
}

impl TaskRepository<'_> {
    pub fn upsert(&self, record: &TaskRecord) -> Result<()> {
        self.db
            .transaction_with_context(RuntimeDbWriteContext::sync("tasks.upsert", "tasks"), |tx| {
                upsert_task_tx(tx, record).map(|_| ())
            })
    }

    pub fn upsert_with_index_changes(
        &self,
        record: &TaskRecord,
        changes: &[RuntimeIndexChange],
    ) -> Result<()> {
        let context = RuntimeDbWriteContext::sync("tasks.upsert", "tasks");
        self.db.transaction_with_context(context, |tx| {
            let _ = upsert_task_tx(tx, record)?;
            insert_runtime_index_changes_tx(tx, changes)
        })
    }

    pub fn latest(&self, task_id: &str) -> Result<Option<TaskRecord>> {
        self.db
            .with_read(|connection| Self::latest_on(connection, task_id))
    }

    pub(crate) async fn latest_async(&self, task_id: &str) -> Result<Option<TaskRecord>> {
        let task_id = task_id.to_owned();
        self.db
            .with_read_async(move |connection| Self::latest_on(connection, &task_id))
            .await
    }

    fn latest_on(connection: &Connection, task_id: &str) -> Result<Option<TaskRecord>> {
        connection
            .query_row(
                "SELECT payload_json FROM tasks WHERE task_id = ?1",
                [task_id],
                |row| row.get::<_, String>(0),
            )
            .optional()?
            .map(|payload| decode_task_payload(&payload))
            .transpose()
    }

    pub fn latest_all(&self) -> Result<Vec<TaskRecord>> {
        self.db.with_read(|connection| {
            let mut statement = connection.prepare(
                "SELECT payload_json
             FROM tasks
             ORDER BY updated_at DESC, created_at DESC, task_id ASC",
            )?;
            let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
            let mut records: Vec<_> = rows
                .map(|row| decode_task_payload(&row?))
                .collect::<Result<_>>()?;
            records.reverse();
            Ok(records)
        })
    }

    pub(crate) fn live_other_than(&self, task_id: &str) -> Result<Vec<TaskRecord>> {
        self.db.with_read(|connection| {
            let mut statement = connection.prepare(
                "SELECT payload_json FROM tasks
                 WHERE status IN ('queued', 'running', 'cancelling') AND task_id != ?1",
            )?;
            let rows = statement.query_map([task_id], |row| row.get::<_, String>(0))?;
            rows.map(|row| decode_task_payload(&row?)).collect()
        })
    }

    pub fn latest_for_agent(&self, agent_id: &str, limit: usize) -> Result<Vec<TaskRecord>> {
        self.query_for_agent(agent_id, RecordListStatus::All, limit)
    }

    #[cfg(test)]
    pub(crate) fn message_waits_for_reply(
        &self,
        agent_id: &str,
        message_id: &str,
    ) -> Result<Vec<TaskRecord>> {
        self.db.with_read(|connection| {
            let mut statement = connection.prepare(
                "SELECT payload_json FROM tasks
             WHERE owner_agent_id = ?1 AND kind = 'agent_message_wait' AND status = 'completed'
               AND json_extract(payload_json, '$.detail.message_id') = ?2
             ORDER BY created_at ASC, task_id ASC",
            )?;
            let rows = statement
                .query_map(params![agent_id, message_id], |row| row.get::<_, String>(0))?;
            rows.map(|row| decode_task_payload(&row?)).collect()
        })
    }

    pub fn activity_watermark_for_agent(&self, agent_id: Option<&str>) -> Result<(u64, u128)> {
        self.db.with_read(|connection| {
            let mut hasher = Sha256::new();
            let mut count = 0u64;
            if let Some(agent_id) = agent_id {
                let mut statement = connection.prepare(
                    "SELECT payload_json
                 FROM tasks
                 WHERE owner_agent_id = ?1
                 ORDER BY task_id ASC",
                )?;
                let rows = statement.query_map([agent_id], |row| row.get::<_, String>(0))?;
                for row in rows {
                    let payload = row?;
                    count += 1;
                    hasher.update(payload.as_bytes());
                    hasher.update(b"\n");
                }
            } else {
                let mut statement = connection.prepare(
                    "SELECT payload_json
                 FROM tasks
                 ORDER BY task_id ASC",
                )?;
                let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
                for row in rows {
                    let payload = row?;
                    count += 1;
                    hasher.update(payload.as_bytes());
                    hasher.update(b"\n");
                }
            }

            let digest = hasher.finalize();
            let mut marker_bytes = [0u8; 16];
            marker_bytes.copy_from_slice(&digest[..16]);
            Ok((count, u128::from_be_bytes(marker_bytes)))
        })
    }

    pub fn active_for_agent(&self, agent_id: &str, limit: usize) -> Result<Vec<TaskRecord>> {
        self.query_for_agent(agent_id, RecordListStatus::Active, limit)
    }

    pub fn terminal_for_agent(&self, agent_id: &str, limit: usize) -> Result<Vec<TaskRecord>> {
        self.query_for_agent(agent_id, RecordListStatus::Terminal, limit)
    }

    pub fn active_owner_agent_ids(&self) -> Result<Vec<String>> {
        self.db.with_read(|connection| {
            let mut statement = connection.prepare(
                "SELECT DISTINCT t.owner_agent_id
             FROM tasks t
             JOIN agent_identities i
               ON i.agent_id = t.owner_agent_id
              AND i.status = 'active'
             WHERE t.status IN ('queued', 'running', 'cancelling')
             ORDER BY t.owner_agent_id ASC",
            )?;
            let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
            rows.collect::<std::result::Result<Vec<_>, _>>()
                .map_err(Into::into)
        })
    }

    fn query_for_agent(
        &self,
        agent_id: &str,
        status: RecordListStatus,
        limit: usize,
    ) -> Result<Vec<TaskRecord>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        self.db.with_read(|connection| {
            holon_storage::task::query_tasks_for_agent(connection, agent_id, status, limit)
        })
    }
}

impl WaitConditionRepository<'_> {
    #[cfg(all(test, holon_lib_test_shard = "d"))]
    pub(crate) fn upsert_qualified_for_fixture(
        &self,
        record: &WaitConditionRecord,
        identity_incarnation: u64,
    ) -> Result<()> {
        use super::work_snapshot::{
            prepare_work_write_tx, register_work_writes_tx, work_wait_write_keys_tx,
            WorkDomainLoadRequest,
        };
        use crate::runtime::resident_work::{WorkCaptureRequest, WorkFamily, WorkKey};

        self.db.transaction(|tx| {
            let scope = crate::runtime::resident_input_evidence::InputEvidenceScope {
                agent_id: record.agent_id.clone(),
                identity_incarnation,
            };
            let keys = work_wait_write_keys_tx(tx, std::slice::from_ref(record))?;
            let proof = prepare_work_write_tx(tx, &scope, &keys)?;
            let actual = upsert_wait_condition_with_writes_tx(tx, record)?
                .wait_ids
                .into_iter()
                .map(|id| WorkKey::new(WorkFamily::Wait, id))
                .collect();
            let state = super::context_inputs::ContextDurableRead::new(tx, &record.agent_id)
                .scope_facts()?
                .state
                .context("Wait fixture requires State")?;
            register_work_writes_tx(
                tx,
                &proof,
                &actual,
                &BTreeSet::new(),
                &state,
                &WorkDomainLoadRequest {
                    capture: WorkCaptureRequest::current(),
                    record_limit: 4096,
                    byte_limit: 16 * 1024 * 1024,
                },
            )?;
            Ok(())
        })
    }

    pub fn upsert(&self, record: &WaitConditionRecord) -> Result<()> {
        self.db.transaction_with_context(
            RuntimeDbWriteContext::sync("wait_conditions.upsert", "wait_conditions"),
            |tx| upsert_wait_condition_tx(tx, record).map(|_| ()),
        )
    }

    pub fn latest_all(&self) -> Result<Vec<WaitConditionRecord>> {
        self.db.with_read(|connection| {
            let mut statement = connection.prepare(
                "SELECT wait_condition_id, agent_id, work_item_id, status, kind, source,
                subject_ref, waiting_for, created_at, updated_at, expires_at,
                resolved_at, cancelled_at, last_turn_id, trigger_message_id, triggered_at,
                wake_sources_json, continuation_json
             FROM wait_conditions
             ORDER BY wait_condition_id ASC",
            )?;
            let rows = statement.query_map([], |row| {
                decode_wait_condition_row(row).map_err(wait_condition_decode_error)
            })?;
            rows.collect::<std::result::Result<Vec<_>, _>>()
                .map_err(|e| anyhow::anyhow!("reading wait conditions: {e}"))
        })
    }

    /// All wait conditions for one agent, in the same id order as
    /// [`WaitConditionRepository::latest_all`], so downstream filters and
    /// `find` selections keep identical semantics while skipping the
    /// full-table decode of every other agent's rows.
    pub fn latest_for_agent(&self, agent_id: &str) -> Result<Vec<WaitConditionRecord>> {
        self.db.with_read(|connection| {
            let mut statement = connection.prepare(
                "SELECT wait_condition_id, agent_id, work_item_id, status, kind, source,
                subject_ref, waiting_for, created_at, updated_at, expires_at,
                resolved_at, cancelled_at, last_turn_id, trigger_message_id, triggered_at,
                wake_sources_json, continuation_json
             FROM wait_conditions
             WHERE agent_id = ?1
             ORDER BY wait_condition_id ASC",
            )?;
            let rows = statement.query_map([agent_id], |row| {
                decode_wait_condition_row(row).map_err(wait_condition_decode_error)
            })?;
            rows.collect::<std::result::Result<Vec<_>, _>>()
                .map_err(|e| anyhow::anyhow!("reading wait conditions: {e}"))
        })
    }

    /// Preserve payload timestamp precision for full-record transition guards.
    #[cfg(test)]
    pub(crate) fn snapshot_for_agent(&self, agent_id: &str) -> Result<Vec<WaitConditionRecord>> {
        self.db.with_read(|connection| {
            let mut statement = connection.prepare(
                "SELECT payload_json FROM wait_conditions
             WHERE agent_id = ?1 ORDER BY wait_condition_id ASC",
            )?;
            let rows = statement.query_map([agent_id], |row| row.get::<_, String>(0))?;
            rows.map(|payload| decode_wait_condition_payload(&payload?))
                .collect()
        })
    }

    pub fn recent(&self, limit: usize) -> Result<Vec<WaitConditionRecord>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        self.db.with_read(|connection| {
            let mut statement = connection.prepare(
                "SELECT wait_condition_id, agent_id, work_item_id, status, kind, source,
                subject_ref, waiting_for, created_at, updated_at, expires_at,
                resolved_at, cancelled_at, last_turn_id, trigger_message_id, triggered_at,
                wake_sources_json, continuation_json
             FROM wait_conditions
             ORDER BY updated_at DESC, created_at DESC, wait_condition_id ASC
             LIMIT ?1",
            )?;
            let rows = statement.query_map([limit], |row| {
                decode_wait_condition_row(row).map_err(wait_condition_decode_error)
            })?;
            let mut records: Vec<_> = rows
                .collect::<std::result::Result<Vec<_>, _>>()
                .map_err(|e| anyhow::anyhow!("reading wait conditions: {e}"))?;
            records.reverse();
            Ok(records)
        })
    }

    pub fn recent_for_agent(
        &self,
        agent_id: &str,
        limit: usize,
    ) -> Result<Vec<WaitConditionRecord>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        self.db.with_read(|connection| {
            let mut statement = connection.prepare(
                "SELECT wait_condition_id, agent_id, work_item_id, status, kind, source,
                subject_ref, waiting_for, created_at, updated_at, expires_at,
                resolved_at, cancelled_at, last_turn_id, trigger_message_id, triggered_at,
                wake_sources_json, continuation_json
             FROM wait_conditions
             WHERE agent_id = ?1
             ORDER BY updated_at DESC, created_at DESC, wait_condition_id ASC
             LIMIT ?2",
            )?;
            let rows = statement.query_map(params![agent_id, limit], |row| {
                decode_wait_condition_row(row).map_err(wait_condition_decode_error)
            })?;
            let mut records: Vec<_> = rows
                .collect::<std::result::Result<Vec<_>, _>>()
                .map_err(|e| anyhow::anyhow!("reading wait conditions: {e}"))?;
            records.reverse();
            Ok(records)
        })
    }

    pub fn for_turn(&self, agent_id: &str, turn_id: &str) -> Result<Vec<WaitConditionRecord>> {
        self.db.with_read(|connection| {
            let mut statement = connection.prepare(
                "SELECT wait_condition_id, agent_id, work_item_id, status, kind, source,
                subject_ref, waiting_for, created_at, updated_at, expires_at,
                resolved_at, cancelled_at, last_turn_id, trigger_message_id, triggered_at,
                wake_sources_json, continuation_json
             FROM wait_conditions
             WHERE agent_id = ?1 AND last_turn_id = ?2
             ORDER BY created_at ASC, wait_condition_id ASC",
            )?;
            let rows = statement.query_map(params![agent_id, turn_id], |row| {
                decode_wait_condition_row(row).map_err(wait_condition_decode_error)
            })?;
            rows.collect::<std::result::Result<Vec<_>, _>>()
                .map_err(|e| anyhow::anyhow!("reading wait conditions for turn: {e}"))
        })
    }

    pub fn active_for_agent(&self, agent_id: &str) -> Result<Vec<WaitConditionRecord>> {
        self.db
            .with_read(|connection| context_active_waits_on(connection, agent_id))
    }

    pub fn unresolved_for_agent(&self, agent_id: &str) -> Result<Vec<WaitConditionRecord>> {
        self.db
            .with_read(|connection| Self::unresolved_for_agent_on(connection, agent_id))
    }

    pub(crate) async fn unresolved_for_agent_async(
        &self,
        agent_id: &str,
    ) -> Result<Vec<WaitConditionRecord>> {
        let agent_id = agent_id.to_owned();
        self.db
            .with_read_async(move |connection| Self::unresolved_for_agent_on(connection, &agent_id))
            .await
    }

    fn unresolved_for_agent_on(
        connection: &Connection,
        agent_id: &str,
    ) -> Result<Vec<WaitConditionRecord>> {
        let mut statement = connection.prepare(
            "SELECT wait_condition_id, agent_id, work_item_id, status, kind, source,
                subject_ref, waiting_for, created_at, updated_at, expires_at,
                resolved_at, cancelled_at, last_turn_id, trigger_message_id, triggered_at,
                wake_sources_json, continuation_json
             FROM wait_conditions
             WHERE agent_id = ?1 AND status IN ('active', 'triggered')
             ORDER BY updated_at DESC, created_at DESC, wait_condition_id ASC",
        )?;
        let rows = statement.query_map([agent_id], |row| {
            decode_wait_condition_row(row).map_err(wait_condition_decode_error)
        })?;
        rows.collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|e| anyhow::anyhow!("reading unresolved wait conditions: {e}"))
    }

    pub fn active_all(&self) -> Result<Vec<WaitConditionRecord>> {
        self.db
            .with_read(|connection| holon_storage::wait::all_active_waits_on(connection))
    }

    pub fn recheck_owner_agent_ids(&self) -> Result<Vec<String>> {
        // Return owned candidates before the per-agent repository reads acquire a lease.
        let rows = self.db.with_read(|connection| {
            let mut statement = connection.prepare(
                "SELECT DISTINCT w.agent_id
             FROM wait_conditions w
             JOIN agent_identities i
               ON i.agent_id = w.agent_id
              AND i.status = 'active'
             WHERE w.status = 'active'
               AND w.work_item_id IS NULL
             ORDER BY w.agent_id ASC",
            )?;
            let rows = statement
                .query_map([], |row| row.get::<_, String>(0))?
                .collect::<std::result::Result<Vec<_>, _>>()?;
            Ok(rows)
        })?;
        let mut owners = BTreeMap::new();
        for agent_id in rows {
            let has_recheck = self
                .active_for_agent(&agent_id)?
                .into_iter()
                .any(|condition| condition.recheck_at().is_some());
            if has_recheck {
                owners.insert(agent_id, ());
            }
        }
        Ok(owners.into_keys().collect())
    }

    pub fn unresolved_all(&self) -> Result<Vec<WaitConditionRecord>> {
        self.db.with_read(|connection| {
            let mut statement = connection.prepare(
                "SELECT wait_condition_id, agent_id, work_item_id, status, kind, source,
                subject_ref, waiting_for, created_at, updated_at, expires_at,
                resolved_at, cancelled_at, last_turn_id, trigger_message_id, triggered_at,
                wake_sources_json, continuation_json
             FROM wait_conditions
             WHERE status IN ('active', 'triggered')
             ORDER BY updated_at DESC, created_at DESC, wait_condition_id ASC",
            )?;
            let rows = statement.query_map([], |row| {
                decode_wait_condition_row(row).map_err(wait_condition_decode_error)
            })?;
            rows.collect::<std::result::Result<Vec<_>, _>>()
                .map_err(|e| anyhow::anyhow!("reading unresolved wait conditions: {e}"))
        })
    }

    pub fn cancel_unresolved_for_agent(
        &self,
        agent_id: &str,
        cancelled_at: chrono::DateTime<Utc>,
    ) -> Result<usize> {
        let context = RuntimeDbWriteContext::sync(
            "wait_conditions.cancel_unresolved_for_agent",
            "wait_conditions",
        );
        self.db.transaction_with_context(context, |tx| {
            let mut statement = tx.prepare(
                "SELECT payload_json
                 FROM wait_conditions
                 WHERE agent_id = ?1 AND status IN ('active', 'triggered')",
            )?;
            let records = statement
                .query_map([agent_id], |row| row.get::<_, String>(0))?
                .map(|row| decode_wait_condition_payload(&row?))
                .collect::<Result<Vec<_>>>()?;
            drop(statement);

            let mut count = 0;
            for mut record in records {
                record.status = WaitConditionStatus::Cancelled;
                record.updated_at = cancelled_at;
                record.cancelled_at = Some(cancelled_at);
                upsert_wait_condition_tx(tx, &record)?;
                count += 1;
            }
            Ok(count)
        })
    }
}

impl QueueEntryRepository<'_> {
    pub fn upsert(&self, record: &QueueEntryRecord) -> Result<()> {
        self.db.transaction_with_context(
            RuntimeDbWriteContext::sync("queue_entries.upsert", "queue_entries"),
            |tx| upsert_queue_entry_tx(tx, record).map(|_| ()),
        )
    }

    pub fn try_claim_queued_message(&self, record: &QueueEntryRecord) -> Result<bool> {
        self.db.transaction_with_context(
            RuntimeDbWriteContext::sync("queue_entries.claim", "queue_entries"),
            |tx| try_claim_queued_message_tx(tx, record),
        )
    }

    pub fn latest(&self, message_id: &str) -> Result<Option<QueueEntryRecord>> {
        self.db
            .with_read(|connection| Self::latest_on(&connection, message_id))
    }

    pub(crate) fn latest_for_preparation(
        &self,
        message_id: &str,
    ) -> Result<Option<QueueEntryRecord>> {
        self.db
            .read_for_preparation(|tx| Self::latest_on(tx, message_id))
    }

    fn latest_on(connection: &Connection, message_id: &str) -> Result<Option<QueueEntryRecord>> {
        connection
            .query_row(
                "SELECT payload_json FROM queue_entries WHERE message_id = ?1",
                [message_id],
                |row| row.get::<_, String>(0),
            )
            .optional()?
            .map(|payload| decode_queue_entry_payload(&payload))
            .transpose()
    }

    pub fn latest_all(&self) -> Result<Vec<QueueEntryRecord>> {
        self.db.with_read(|connection| {
            let mut statement = connection.prepare(
                "SELECT payload_json
             FROM queue_entries
             ORDER BY updated_at DESC, created_at DESC, message_id ASC",
            )?;
            let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
            let mut records: Vec<_> = rows
                .map(|row| decode_queue_entry_payload(&row?))
                .collect::<Result<_>>()?;
            records.reverse();
            Ok(records)
        })
    }

    pub(crate) fn queued_internal_followups_for_agent(
        &self,
        agent_id: &str,
    ) -> Result<Vec<(QueueEntryRecord, MessageEnvelope)>> {
        let connection = self.db.connection()?;
        let mut statement = connection.prepare(
            "SELECT q.payload_json, m.payload_json
             FROM queue_entries q
             JOIN messages m ON m.message_id = q.message_id AND m.agent_id = q.agent_id
             WHERE q.agent_id = ?1 AND q.status = ?2 AND m.kind = ?3
             ORDER BY q.updated_at DESC, q.created_at DESC, q.message_id ASC",
        )?;
        let rows = statement.query_map(
            params![
                agent_id,
                enum_string(&crate::types::QueueEntryStatus::Queued)?,
                enum_string(&crate::types::MessageKind::InternalFollowup)?,
            ],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )?;
        let mut records = rows
            .map(|row| {
                let (queue, message) = row?;
                Ok((
                    decode_queue_entry_payload(&queue)?,
                    decode_message_payload(&message)?,
                ))
            })
            .collect::<Result<Vec<_>>>()?;
        records.reverse();
        Ok(records)
    }

    pub fn recent(&self, agent_id: Option<&str>, limit: usize) -> Result<Vec<QueueEntryRecord>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        self.db
            .with_read(|connection| Self::recent_on(&connection, agent_id, limit))
    }

    pub(crate) fn dequeued_for_preparation(&self, agent_id: &str) -> Result<Vec<QueueEntryRecord>> {
        self.db.read_for_preparation(|tx| {
            let mut statement = tx.prepare(
                "SELECT payload_json FROM queue_entries
                 WHERE agent_id=?1 AND status='dequeued'
                 ORDER BY updated_at ASC, created_at ASC, message_id DESC",
            )?;
            let rows = statement.query_map([agent_id], |row| row.get::<_, String>(0))?;
            rows.map(|row| {
                let entry = decode_queue_entry_payload(&row?)?;
                anyhow::ensure!(
                    entry.agent_id == agent_id && entry.status == QueueEntryStatus::Dequeued,
                    "retained queue claim differs from its normalized row"
                );
                Ok(entry)
            })
            .collect()
        })
    }

    #[cfg(test)]
    pub(crate) fn recent_for_preparation(
        &self,
        agent_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<QueueEntryRecord>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        self.db
            .read_for_preparation(|tx| Self::recent_on(tx, agent_id, limit))
    }

    fn recent_on(
        connection: &Connection,
        agent_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<QueueEntryRecord>> {
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let mut records = if let Some(agent_id) = agent_id {
            let mut statement = connection.prepare(
                "SELECT payload_json
                 FROM queue_entries
                 WHERE agent_id = ?1
                 ORDER BY updated_at DESC, created_at DESC, message_id ASC
                 LIMIT ?2",
            )?;
            let rows =
                statement.query_map(params![agent_id, limit], |row| row.get::<_, String>(0))?;
            rows.map(|row| decode_queue_entry_payload(&row?))
                .collect::<Result<Vec<_>>>()?
        } else {
            let mut statement = connection.prepare(
                "SELECT payload_json
                 FROM queue_entries
                 ORDER BY updated_at DESC, created_at DESC, message_id ASC
                 LIMIT ?1",
            )?;
            let rows = statement.query_map([limit], |row| row.get::<_, String>(0))?;
            rows.map(|row| decode_queue_entry_payload(&row?))
                .collect::<Result<Vec<_>>>()?
        };
        records.reverse();
        Ok(records)
    }

    /// Returns true if the given agent has any messages currently queued.
    pub fn has_queued_for_agent(&self, agent_id: &str) -> Result<bool> {
        self.db.with_read(|connection| {
            let status = enum_string(&crate::types::QueueEntryStatus::Queued)?;
            let interrupted_status = enum_string(&crate::types::QueueEntryStatus::Interrupted)?;
            let exists: Option<i64> = connection
                .query_row(
                    "SELECT 1 FROM queue_entries WHERE agent_id = ?1 AND status IN (?2, ?3) LIMIT 1",
                    params![agent_id, status, interrupted_status],
                    |row| row.get::<_, i64>(0),
                )
                .optional()?;
            Ok(exists.is_some())
        })
    }

    pub fn recovery_candidate_agent_ids(&self) -> Result<Vec<String>> {
        self.db.with_read(|connection| {
            let queued_status = enum_string(&crate::types::QueueEntryStatus::Queued)?;
            let dequeued_status = enum_string(&crate::types::QueueEntryStatus::Dequeued)?;
            let interrupted_status = enum_string(&crate::types::QueueEntryStatus::Interrupted)?;
            let mut statement = connection.prepare(
                "SELECT DISTINCT q.agent_id
             FROM queue_entries q
             JOIN agent_identities i
               ON i.agent_id = q.agent_id
              AND i.status = 'active'
             WHERE q.status IN (?1, ?2, ?3)
             ORDER BY q.agent_id ASC",
            )?;
            let rows = statement.query_map(
                params![queued_status, dequeued_status, interrupted_status],
                |row| row.get::<_, String>(0),
            )?;
            rows.collect::<std::result::Result<Vec<_>, _>>()
                .map_err(Into::into)
        })
    }

    pub fn has_interrupted_for_agent(&self, agent_id: &str) -> Result<bool> {
        self.db.with_read(|connection| {
            let interrupted_status = enum_string(&crate::types::QueueEntryStatus::Interrupted)?;
            let exists: Option<i64> = connection
                .query_row(
                    "SELECT 1 FROM queue_entries WHERE agent_id = ?1 AND status = ?2 LIMIT 1",
                    params![agent_id, interrupted_status],
                    |row| row.get::<_, i64>(0),
                )
                .optional()?;
            Ok(exists.is_some())
        })
    }

    /// Returns only entries currently queued for a specific agent.
    pub fn queued_for_agent(&self, agent_id: &str) -> Result<Vec<QueueEntryRecord>> {
        self.db.with_read(|connection| {
            let queued_status = enum_string(&crate::types::QueueEntryStatus::Queued)?;
            let interrupted_status = enum_string(&crate::types::QueueEntryStatus::Interrupted)?;
            let mut statement = connection.prepare(
                "SELECT payload_json
             FROM queue_entries
             WHERE agent_id = ?1 AND status IN (?2, ?3)
             ORDER BY updated_at DESC, created_at DESC, message_id ASC",
            )?;
            let rows = statement.query_map(
                params![agent_id, queued_status, interrupted_status],
                |row| row.get::<_, String>(0),
            )?;
            let mut records: Vec<_> = rows
                .map(|row| decode_queue_entry_payload(&row?))
                .collect::<Result<_>>()?;
            records.reverse();
            Ok(records)
        })
    }

    /// Abort all pending (Queued or Interrupted) queue entries for an agent.
    ///
    /// Used during agent stop/deletion to prevent orphaned entries that would
    /// never be consumed. Returns the number of entries aborted.
    pub fn abort_pending_for_agent(&self, agent_id: &str) -> Result<usize> {
        let entries = self.queued_for_agent(agent_id)?;
        let now = chrono::Utc::now();
        let mut count = 0;
        for mut entry in entries {
            entry.status = QueueEntryStatus::Aborted;
            entry.updated_at = now;
            self.upsert(&entry)?;
            count += 1;
        }
        Ok(count)
    }
}

/// Original timer cancellation ACK; keys come only from actual SQL exits.
#[derive(Default)]
pub(in crate::runtime_db) struct TimerCancellationWrites {
    pub cancelled_timers: usize,
    pub timer_ids: std::collections::BTreeSet<String>,
    pub wake_pairs: std::collections::BTreeSet<(String, String)>,
    pub queue_entries: Vec<QueueEntryRecord>,
}
fn cancel_active_timers_for_agent_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    cancelled_at: chrono::DateTime<Utc>,
) -> Result<usize> {
    Ok(cancel_active_timers_with_writes_tx(tx, agent_id, cancelled_at)?.cancelled_timers)
}

pub(in crate::runtime_db) fn cancel_active_timers_with_writes_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    cancelled_at: chrono::DateTime<Utc>,
) -> Result<TimerCancellationWrites> {
    let mut statement = tx.prepare(
        "SELECT payload_json
             FROM timers
             WHERE agent_id = ?1 AND status IN ('active','paused')",
    )?;
    let records = statement
        .query_map([agent_id], |row| row.get::<_, String>(0))?
        .map(|row| decode_timer_payload(&row?))
        .collect::<Result<Vec<_>>>()?;
    drop(statement);

    let mut writes = TimerCancellationWrites::default();
    for mut record in records {
        record.status = TimerStatus::Cancelled;
        record.paused_remaining_ms = None;
        if upsert_timer_with_write_tx(tx, &record)? {
            writes.timer_ids.insert(record.id.clone());
        }

        let message_ids = {
            let mut wake_statement = tx.prepare(
                "SELECT message_id
                     FROM timer_wakes
                     WHERE timer_id = ?1 AND status = 'pending'",
            )?;
            let message_ids = wake_statement
                .query_map([&record.id], |row| row.get::<_, String>(0))?
                .collect::<std::result::Result<Vec<_>, _>>()?;
            message_ids
        };
        // RETURNING is the actual write exit; the original predicate and one
        // bulk UPDATE stay intact, including independently pending old wakes.
        let mut update = tx.prepare(
            "UPDATE timer_wakes SET status='cancelled', updated_at=?2, cancelled_at=?2
             WHERE timer_id=?1 AND status='pending' RETURNING timer_id,message_id",
        )?;
        for row in update.query_map(params![record.id, timestamp(cancelled_at)], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })? {
            writes.wake_pairs.insert(row?);
        }
        drop(update);
        for message_id in message_ids {
            let payload = tx
                .query_row(
                    "SELECT payload_json
                         FROM queue_entries
                         WHERE message_id = ?1 AND status IN ('queued', 'interrupted')",
                    [&message_id],
                    |row| row.get::<_, String>(0),
                )
                .optional()?;
            if let Some(payload) = payload {
                let mut entry = decode_queue_entry_payload(&payload)?;
                entry.status = QueueEntryStatus::Dropped;
                entry.updated_at = cancelled_at;
                if upsert_queue_entry_tx(tx, &entry)? {
                    writes.queue_entries.push(entry);
                }
            }
        }
        writes.cancelled_timers += 1;
    }
    Ok(writes)
}

pub(crate) struct ScopedTimerWakeRecovery {
    pub result: TimerWakeRecoveryResult,
    pub queue_entries: Vec<QueueEntryRecord>,
    pub scope_facts: super::context_inputs::ContextScopeFacts,
    pub scheduling_ack: super::scheduling_snapshot::SchedulingMaintenanceAck,
}

pub(in crate::runtime_db) struct TimerWakeNormalizationInput {
    pub live_messages: Vec<(QueueEntryRecord, MessageEnvelope)>,
    pub pending_wakes: Vec<(String, String, i64)>,
}
pub(in crate::runtime_db) struct TimerWakeNormalizationWrites {
    pub result: TimerWakeRecoveryResult,
    pub wake_pairs: BTreeSet<(String, String)>,
}
// Bootstrap admission and the retirement actor must select the same finite
// sources. A missing/foreign Message is not terminal proof and stays pending.
pub(in crate::runtime_db) const PENDING_TERMINAL_TIMER_WAKE_SOURCES: &str = "timer_wakes w
     JOIN timers t ON t.timer_id = w.timer_id
     JOIN queue_entries q ON q.message_id = w.message_id AND q.agent_id = t.agent_id
     JOIN messages m ON m.message_id = w.message_id AND m.agent_id = t.agent_id
     WHERE w.status = 'pending'
       AND q.status IN ('processed', 'aborted', 'dropped')";

pub(in crate::runtime_db) fn read_timer_wake_normalization_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
) -> Result<TimerWakeNormalizationInput> {
    let live_messages = {
        // A queue row alone is not a recovery obligation. Queue-only legacy
        // ticks qualify at selection; independent Wake/Wait roots and
        // interrupted consumption retain their recovery and cancellation rules.
        let mut statement = tx.prepare(
            "SELECT q.payload_json, m.payload_json
             FROM queue_entries q
             JOIN messages m ON m.message_id = q.message_id AND m.agent_id = q.agent_id
             WHERE q.agent_id = ?1 AND q.status IN ('queued', 'interrupted')
               AND (m.kind = 'timer_tick' OR q.message_id IN (
                   SELECT w.message_id FROM timer_wakes w JOIN timers t ON t.timer_id=w.timer_id
                   WHERE t.agent_id=?1 AND w.status='pending'
               ))
               AND (q.status = 'interrupted' OR EXISTS (
                        SELECT 1 FROM wait_conditions c
                        WHERE c.agent_id=q.agent_id AND c.identity_incarnation=q.identity_incarnation
                          AND c.kind='timer' AND c.status='triggered'
                          AND c.trigger_message_id=q.message_id
                    ) OR EXISTS (
                        SELECT 1 FROM timer_wakes w JOIN timers t ON t.timer_id=w.timer_id
                        WHERE w.message_id=q.message_id AND t.agent_id=q.agent_id
                          AND t.identity_incarnation=q.identity_incarnation
                          AND CASE WHEN json_valid(m.payload_json) THEN
                              w.timer_id=json_extract(m.payload_json, '$.origin.timer_id')
                              AND (w.status IN ('cancelled', 'incorporated') OR (
                                   w.status='pending' AND
                                   json_type(m.payload_json, '$.metadata.timer_fire_count') IS NULL
                              ))
                              ELSE 0 END
                    ))
             ORDER BY q.created_at ASC, q.message_id ASC",
        )?;
        let rows = statement.query_map([agent_id], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        rows.map(|row| {
            let (queue_payload, message_payload) = row?;
            Ok((
                decode_queue_entry_payload(&queue_payload)?,
                decode_message_payload(&message_payload)?,
            ))
        })
        .collect::<Result<Vec<_>>>()?
    };
    let pending_wakes = {
        let mut statement = tx.prepare(
            "SELECT w.timer_id, w.message_id, w.fire_count
             FROM timer_wakes w
             JOIN timers t ON t.timer_id = w.timer_id
             WHERE t.agent_id = ?1 AND w.status = 'pending'",
        )?;
        let rows = statement.query_map([agent_id], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
            ))
        })?;
        rows.collect::<std::result::Result<Vec<_>, _>>()?
    };

    Ok(TimerWakeNormalizationInput {
        live_messages,
        pending_wakes,
    })
}

pub(in crate::runtime_db) fn normalize_timer_wakes_at_with_writes_tx(
    tx: &Transaction<'_>,
    input: TimerWakeNormalizationInput,
    recovered_at: DateTime<Utc>,
) -> Result<TimerWakeNormalizationWrites> {
    let TimerWakeNormalizationInput {
        live_messages,
        pending_wakes,
    } = input;
    let mut result = TimerWakeRecoveryResult::default();
    let mut actual = BTreeSet::new();
    let mut wakes_by_timer = BTreeMap::new();
    let terminal_source_sql = format!(
        "SELECT q.agent_id, q.status, q.payload_json
         FROM {PENDING_TERMINAL_TIMER_WAKE_SOURCES}
           AND w.timer_id = ?1 AND w.message_id = ?2"
    );
    for (timer_id, message_id, fire_count) in pending_wakes {
        // The current-incarnation dead-letter receipt, not the rejected
        // envelope, proves this queue row can no longer consume the Wake.
        // Never retire an independently admitted consumption here.
        let quarantined_owner: Option<String> = tx
            .query_row(
                "SELECT q.agent_id
                 FROM queue_entries q
                 JOIN queue_message_dispositions d ON d.agent_id=q.agent_id
                   AND d.message_id=q.message_id AND d.identity_incarnation=q.identity_incarnation
                 JOIN timers t ON t.timer_id=?1 AND t.agent_id=q.agent_id
                   AND t.identity_incarnation=q.identity_incarnation
                 JOIN agent_identities i ON i.agent_id=q.agent_id
                   AND i.status='active'
                   AND CASE WHEN json_valid(i.payload_json) THEN
                     CASE WHEN json_extract(i.payload_json,'$.agent_id')=i.agent_id
                            AND json_extract(i.payload_json,'$.status')=i.status THEN
                       CASE WHEN json_type(i.payload_json,'$.incarnation') IS NULL THEN 1
                            WHEN json_type(i.payload_json,'$.incarnation')='integer'
                               THEN json_extract(i.payload_json,'$.incarnation') END
                     END
                   END=q.identity_incarnation
                 WHERE q.message_id=?2 AND q.status='quarantined' AND d.disposition='dead_lettered'",
                params![timer_id, message_id],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(owner) = quarantined_owner {
            if !timer_message_has_unsettled_consumption_tx(tx, &owner, &message_id)? {
                let changed = tx.execute(
                    "UPDATE timer_wakes
                     SET status='cancelled', updated_at=MAX(updated_at,?4), cancelled_at=?4
                     WHERE timer_id=?1 AND message_id=?2 AND fire_count=?3 AND status='pending'",
                    params![timer_id, message_id, fire_count, timestamp(recovered_at)],
                )?;
                if changed == 1 {
                    actual.insert((timer_id, message_id));
                    result.invalidated_wakes += 1;
                    continue;
                }
            }
        }
        let entry = tx
            .query_row(&terminal_source_sql, params![timer_id, message_id], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })
            .optional()?
            .map(|(owner, status, payload)| -> Result<QueueEntryRecord> {
                let entry = decode_queue_entry_payload(&payload)?;
                anyhow::ensure!(
                    entry.agent_id == owner
                        && entry.message_id == message_id
                        && enum_string(&entry.status)? == status,
                    "timer recovery terminal Queue columns differ from canonical payload"
                );
                Ok(entry)
            })
            .transpose()?;
        if let Some(entry) = entry {
            if retire_terminal_timer_wake_tx(tx, &entry, recovered_at)? {
                actual.insert((timer_id, message_id));
                result.invalidated_wakes += 1;
                continue;
            }
        }
        wakes_by_timer.insert(timer_id, (message_id, fire_count));
    }
    let mut messages_by_timer = BTreeMap::<String, Vec<(QueueEntryRecord, MessageEnvelope)>>::new();
    for (entry, message) in live_messages {
        let MessageOrigin::Timer { timer_id } = &message.origin else {
            continue;
        };
        messages_by_timer
            .entry(timer_id.clone())
            .or_default()
            .push((entry, message));
    }

    for (timer_id, messages) in messages_by_timer {
        let timer = timer_tx(tx, &timer_id)?;
        let timer_accepts_wake = timer.as_ref().is_some_and(|timer| {
            matches!(
                timer.status,
                TimerStatus::Active | TimerStatus::Paused | TimerStatus::Completed
            )
        });
        let existing_wake = wakes_by_timer.remove(&timer_id);
        let mut first_recoverable = None;
        if timer_accepts_wake && existing_wake.is_none() {
            for (index, (_, message)) in messages.iter().enumerate() {
                let cancelled = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM timer_wakes
                     WHERE timer_id = ?1 AND message_id = ?2 AND status = 'cancelled')",
                    params![timer_id, message.id],
                    |row| row.get::<_, bool>(0),
                )?;
                if !cancelled {
                    first_recoverable = Some(index);
                    break;
                }
            }
        }
        let keep_index = if timer_accepts_wake {
            existing_wake
                .as_ref()
                .and_then(|(message_id, _)| {
                    messages
                        .iter()
                        .position(|(_, message)| message.id == *message_id)
                })
                .or(first_recoverable)
        } else {
            None
        };

        for (index, (mut entry, _)) in messages.iter().cloned().enumerate() {
            if Some(index) == keep_index {
                continue;
            }
            if timer_message_has_unsettled_consumption_tx(tx, &entry.agent_id, &entry.message_id)? {
                continue;
            }
            entry.status = QueueEntryStatus::Dropped;
            entry.updated_at = recovered_at.max(entry.updated_at);
            upsert_queue_entry_tx(tx, &entry)?;
            if existing_wake
                .as_ref()
                .is_some_and(|(message_id, _)| message_id == &entry.message_id)
                && tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM timer_wakes
                     WHERE timer_id = ?1 AND message_id = ?2 AND status = 'cancelled')",
                    params![timer_id, entry.message_id],
                    |row| row.get::<_, bool>(0),
                )?
            {
                actual.insert((timer_id.clone(), entry.message_id.clone()));
            }
            result.dropped_message_ids.push(entry.message_id);
        }

        match keep_index {
            Some(index) => {
                let (entry, message) = &messages[index];
                if existing_wake
                    .as_ref()
                    .is_some_and(|(message_id, _)| message_id == &message.id)
                {
                    result.retained_wakes += 1;
                    continue;
                }
                let fire_count = message
                    .metadata
                    .as_ref()
                    .and_then(|metadata| metadata.get("timer_fire_count"))
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or_else(|| timer.as_ref().map_or(1, |timer| timer.fire_count.max(1)));
                // A wake row for this exact pair may already exist when a claimed
                // message was restored to the queue after a restart. Reactivate it
                // instead of inserting a duplicate row for the composite primary key.
                let now = timestamp(recovered_at);
                let reactivated = tx.execute(
                    "UPDATE timer_wakes
                     SET status = 'pending', fire_count = ?3, updated_at = ?4,
                         incorporated_at = NULL, cancelled_at = NULL
                     WHERE timer_id = ?1 AND message_id = ?2 AND status = 'incorporated'",
                    params![timer_id, message.id, fire_count as i64, now],
                )?;
                if reactivated > 0 {
                    actual.insert((timer_id.clone(), message.id.clone()));
                    result.reactivated_wakes += reactivated;
                    continue;
                }
                let created_at = timestamp(entry.created_at);
                tx.execute(
                    "INSERT INTO timer_wakes
                     (timer_id, message_id, fire_count, status, created_at, updated_at)
                     VALUES (?1, ?2, ?3, 'pending', ?4, ?4)",
                    params![timer_id, message.id, fire_count as i64, created_at],
                )?;
                actual.insert((timer_id.clone(), message.id.clone()));
                result.created_wakes += 1;
            }
            None => {
                if let Some((message_id, fire_count)) = existing_wake {
                    let retained = tx.query_row(
                        "SELECT EXISTS(SELECT 1 FROM timer_wakes
                         WHERE timer_id = ?1 AND message_id = ?2
                           AND fire_count = ?3 AND status = 'pending')",
                        params![timer_id, message_id, fire_count],
                        |row| row.get::<_, bool>(0),
                    )?;
                    result.retained_wakes += usize::from(retained);
                    result.invalidated_wakes += usize::from(!retained);
                }
            }
        }
    }

    // Absence from the queued/interrupted scan is not proof of terminality.
    result.retained_wakes += wakes_by_timer.len();
    Ok(TimerWakeNormalizationWrites {
        result,
        wake_pairs: actual,
    })
}

fn probe_noop_timer_wakes_tx(
    tx: &Transaction<'_>,
    input: TimerWakeNormalizationInput,
) -> Result<Option<TimerWakeRecoveryResult>> {
    let TimerWakeNormalizationInput {
        live_messages,
        pending_wakes,
    } = input;
    let mut retained_wakes = 0usize;
    let mut wakes_by_timer = BTreeMap::new();
    let terminal_source_sql = format!(
        "SELECT 1 FROM {PENDING_TERMINAL_TIMER_WAKE_SOURCES}
           AND w.timer_id = ?1 AND w.message_id = ?2
         LIMIT 1"
    );
    for (timer_id, message_id, fire_count) in pending_wakes {
        let quarantined_owner: Option<String> = tx
            .query_row(
                "SELECT q.agent_id
                 FROM queue_entries q
                 JOIN queue_message_dispositions d ON d.agent_id=q.agent_id
                   AND d.message_id=q.message_id AND d.identity_incarnation=q.identity_incarnation
                 JOIN timers t ON t.timer_id=?1 AND t.agent_id=q.agent_id
                   AND t.identity_incarnation=q.identity_incarnation
                 JOIN agent_identities i ON i.agent_id=q.agent_id
                   AND i.status='active'
                   AND CASE WHEN json_valid(i.payload_json) THEN
                     CASE WHEN json_extract(i.payload_json,'$.agent_id')=i.agent_id
                            AND json_extract(i.payload_json,'$.status')=i.status THEN
                       CASE WHEN json_type(i.payload_json,'$.incarnation') IS NULL THEN 1
                            WHEN json_type(i.payload_json,'$.incarnation')='integer'
                               THEN json_extract(i.payload_json,'$.incarnation') END
                     END
                   END=q.identity_incarnation
                 WHERE q.message_id=?2 AND q.status='quarantined' AND d.disposition='dead_lettered'",
                params![timer_id, message_id],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(owner) = quarantined_owner {
            if !timer_message_has_unsettled_consumption_tx(tx, &owner, &message_id)? {
                return Ok(None);
            }
        }
        let has_terminal_source = tx
            .query_row(&terminal_source_sql, params![timer_id, message_id], |row| {
                row.get::<_, i64>(0)
            })
            .optional()?
            .is_some();
        if has_terminal_source {
            return Ok(None);
        }
        if wakes_by_timer
            .insert(timer_id, (message_id, fire_count))
            .is_some()
        {
            return Ok(None);
        }
    }

    let mut messages_by_timer = BTreeMap::<String, Vec<(QueueEntryRecord, MessageEnvelope)>>::new();
    for (entry, message) in live_messages {
        let MessageOrigin::Timer { timer_id } = &message.origin else {
            continue;
        };
        messages_by_timer
            .entry(timer_id.clone())
            .or_default()
            .push((entry, message));
    }

    for (timer_id, messages) in messages_by_timer {
        let timer = timer_tx(tx, &timer_id)?;
        let timer_accepts_wake = timer.as_ref().is_some_and(|timer| {
            matches!(
                timer.status,
                TimerStatus::Active | TimerStatus::Paused | TimerStatus::Completed
            )
        });
        let existing_wake = wakes_by_timer.remove(&timer_id);
        let mut first_recoverable = None;
        if timer_accepts_wake && existing_wake.is_none() {
            for (index, (_, message)) in messages.iter().enumerate() {
                let cancelled = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM timer_wakes
                     WHERE timer_id = ?1 AND message_id = ?2 AND status = 'cancelled')",
                    params![timer_id, message.id],
                    |row| row.get::<_, bool>(0),
                )?;
                if !cancelled {
                    first_recoverable = Some(index);
                    break;
                }
            }
        }
        let keep_index = if timer_accepts_wake {
            existing_wake
                .as_ref()
                .and_then(|(message_id, _)| {
                    messages
                        .iter()
                        .position(|(_, message)| message.id == *message_id)
                })
                .or(first_recoverable)
        } else {
            None
        };

        for (index, (entry, _)) in messages.iter().enumerate() {
            if Some(index) == keep_index {
                continue;
            }
            if timer_message_has_unsettled_consumption_tx(tx, &entry.agent_id, &entry.message_id)? {
                continue;
            }
            return Ok(None);
        }

        match keep_index {
            Some(index) => {
                let (_, message) = &messages[index];
                if existing_wake
                    .as_ref()
                    .is_some_and(|(message_id, _)| message_id == &message.id)
                {
                    retained_wakes += 1;
                } else {
                    return Ok(None);
                }
            }
            None => {
                if let Some((message_id, fire_count)) = existing_wake {
                    let retained = tx.query_row(
                        "SELECT EXISTS(SELECT 1 FROM timer_wakes
                         WHERE timer_id = ?1 AND message_id = ?2
                           AND fire_count = ?3 AND status = 'pending')",
                        params![timer_id, message_id, fire_count],
                        |row| row.get::<_, bool>(0),
                    )?;
                    if !retained {
                        return Ok(None);
                    }
                    retained_wakes += 1;
                }
            }
        }
    }

    retained_wakes += wakes_by_timer.len();
    Ok(Some(TimerWakeRecoveryResult {
        retained_wakes,
        ..Default::default()
    }))
}

fn cancelled_timers_with_waits_tx(tx: &Transaction<'_>, agent: &str) -> Result<Vec<TimerRecord>> {
    let mut query = tx.prepare("SELECT t.payload_json FROM timers t WHERE t.agent_id=?1 AND t.status='cancelled' AND EXISTS(SELECT 1 FROM wait_conditions w WHERE w.agent_id=t.agent_id AND w.subject_ref=t.timer_id AND w.kind='timer' AND w.status IN ('active','triggered')) ORDER BY t.timer_id")?;
    let mut rows = query.query([agent])?;
    let mut timers = Vec::new();
    while let Some(row) = rows.next()? {
        let payload = borrowed_sql_text(row, 0)?;
        reserve_source_vec_slot(&mut timers)?;
        timers.push(decode_timer_payload(payload)?);
    }
    Ok(timers)
}

fn settle_recovered_timer_waits_tx(
    tx: &Transaction<'_>,
    timers: &[TimerRecord],
    recovered_at: DateTime<Utc>,
    result: &mut TimerWakeRecoveryResult,
) -> Result<()> {
    // A genuine pre-protocol wait still owns its hold. Do not repair a
    // missing registration in an already initialized partition here.
    let before_execution_partition = match timers.first() {
        Some(timer) => !tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM execution_protocol_partitions WHERE agent_id=?1)",
            [&timer.agent_id],
            |row| row.get::<_, bool>(0),
        )?,
        None => false,
    };
    for timer in timers {
        let settlement = settle_cancelled_timer_waits_tx(
            tx,
            timer,
            recovered_at,
            None,
            before_execution_partition,
        )?;
        result
            .settled_wait_conditions
            .extend(settlement.wait_conditions);
        result.work_items.extend(settlement.work_items);
        result.audit_events.extend(settlement.audit_events);
    }
    Ok(())
}

fn normalize_timer_wakes_for_recovery_tx(
    tx: &Transaction<'_>,
    agent: &str,
    recovered_at: DateTime<Utc>,
) -> Result<TimerWakeRecoveryResult> {
    let timers = cancelled_timers_with_waits_tx(tx, agent)?;
    let mut result = normalize_timer_wakes_at_with_writes_tx(
        tx,
        read_timer_wake_normalization_tx(tx, agent)?,
        recovered_at,
    )?
    .result;
    settle_recovered_timer_waits_tx(tx, &timers, recovered_at, &mut result)?;
    Ok(result)
}

impl TimerRepository<'_> {
    pub fn cancel_active_for_agent(
        &self,
        agent_id: &str,
        cancelled_at: chrono::DateTime<Utc>,
    ) -> Result<usize> {
        self.db
            .transaction(|tx| cancel_active_timers_for_agent_tx(tx, agent_id, cancelled_at))
    }

    pub fn pending_wake(&self, timer_id: &str) -> Result<Option<TimerWakeRecord>> {
        self.db.with_read(|connection| {
            let row = connection
                .query_row(
                    "SELECT timer_id, message_id, fire_count, status, created_at, updated_at,
                        incorporated_at, cancelled_at
                 FROM timer_wakes
                 WHERE timer_id = ?1 AND status = 'pending'",
                    [timer_id],
                    |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, String>(1)?,
                            row.get::<_, i64>(2)?,
                            row.get::<_, String>(4)?,
                            row.get::<_, String>(5)?,
                            row.get::<_, Option<String>>(6)?,
                            row.get::<_, Option<String>>(7)?,
                        ))
                    },
                )
                .optional()?;
            row.map(
                |(
                    timer_id,
                    message_id,
                    fire_count,
                    created_at,
                    updated_at,
                    incorporated_at,
                    cancelled_at,
                )| {
                    Ok(TimerWakeRecord {
                        timer_id,
                        message_id,
                        fire_count: u64::try_from(fire_count)
                            .context("timer wake fire_count is negative")?,
                        status: TimerWakeStatus::Pending,
                        created_at: parse_timestamp(&created_at)?,
                        updated_at: parse_timestamp(&updated_at)?,
                        incorporated_at: incorporated_at
                            .map(|value| parse_timestamp(&value))
                            .transpose()?,
                        cancelled_at: cancelled_at
                            .map(|value| parse_timestamp(&value))
                            .transpose()?,
                    })
                },
            )
            .transpose()
        })
    }

    pub fn active_owner_agent_ids(&self) -> Result<Vec<String>> {
        self.db.with_read(|connection| {
            let mut statement = connection.prepare(
                "SELECT DISTINCT t.agent_id
             FROM timers t
             JOIN agent_identities i
               ON i.agent_id = t.agent_id
              AND i.status = 'active'
             WHERE t.status IN ('active', 'scheduled')
             UNION
             SELECT DISTINCT t.agent_id
             FROM timer_wakes w
             JOIN timers t ON t.timer_id = w.timer_id
             JOIN agent_identities i
               ON i.agent_id = t.agent_id
              AND i.status = 'active'
             WHERE w.status = 'pending'
             ORDER BY 1 ASC",
            )?;
            let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
            rows.collect::<std::result::Result<Vec<_>, _>>()
                .map_err(Into::into)
        })
    }

    pub fn normalize_wakes_for_recovery(
        &self,
        agent_id: &str,
        recovered_at: DateTime<Utc>,
    ) -> Result<TimerWakeRecoveryResult> {
        self.db
            .transaction(|tx| normalize_timer_wakes_for_recovery_tx(tx, agent_id, recovered_at))
    }

    /// Read-first bootstrap timer-wake normalization guarded by an active,
    /// idle single-owner `MutationReservation` for `scope`.
    ///
    /// Probes on `read_for_preparation` (`DEFERRED` read-only snapshot) using
    /// the full `prepare_bootstrap_wake_normalization_tx` + `observe_inputs_tx`
    /// + `finish_noop_probe_tx` proof chain. Returns without taking a writer
    /// turn or opening an empty `MutationReservation` ticket only when zero
    /// timer/queue/wake/wait mutations are needed, `scope_facts` matches
    /// `expected_facts`, and `scheduling_domain_current` already exists at a
    /// matching revision. Otherwise re-reads and executes the full atomic
    /// `IMMEDIATE` write path from scratch.
    pub(crate) fn normalize_wakes_for_recovery_in_scope_reserved(
        &self,
        scope: &crate::runtime::resident_input_evidence::InputEvidenceScope,
        budget: &crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger,
        recovered_at: DateTime<Utc>,
        expected_facts: &super::context_inputs::ContextScopeFacts,
        reservation: &mut crate::runtime::mutation_owner::MutationReservation,
    ) -> Result<ScopedTimerWakeRecovery> {
        use crate::runtime::mutation_owner::{
            IdentityMutationFacts, KnownCommit, MutationReservation,
        };

        reservation.validate_idle_for_scope(scope)?;
        let probe =
            self.db
                .read_for_preparation_labelled("bootstrap.timer_wake_noop_probe", |tx| {
                    if !cancelled_timers_with_waits_tx(tx, &scope.agent_id)?.is_empty() {
                        return Ok(None);
                    }
                    let proof =
                        super::scheduling_snapshot::prepare_bootstrap_wake_normalization_tx(
                            tx, scope, budget,
                        )?;
                    let input = read_timer_wake_normalization_tx(tx, &scope.agent_id)?;
                    let proof = proof.observe_inputs_tx(tx, &input)?;
                    let Some(result) = probe_noop_timer_wakes_tx(tx, input)? else {
                        return Ok(None);
                    };
                    let scope_facts =
                        super::context_inputs::ContextDurableRead::new(tx, &scope.agent_id)
                            .scope_facts()?;
                    if !scope_facts.identity.as_ref().is_some_and(|identity| {
                        identity.incarnation == scope.identity_incarnation
                            && identity.status == AgentRegistryStatus::Active
                    }) || &scope_facts != expected_facts
                    {
                        return Ok(None);
                    }
                    let Some(scheduling_ack) = proof.finish_noop_probe_tx(tx)? else {
                        return Ok(None);
                    };
                    Ok(Some(ScopedTimerWakeRecovery {
                        result,
                        queue_entries: Vec::new(),
                        scope_facts,
                        scheduling_ack,
                    }))
                });

        match probe {
            Ok(Some(noop)) => {
                reservation.validate_idle_for_scope(scope)?;
                return Ok(noop);
            }
            Ok(None) => {}
            Err(error)
                if error.is::<super::RuntimeDbRetryableError>()
                    || error.is::<super::RuntimeDbProtectionError>() =>
            {
                return Err(error);
            }
            Err(_) => {
                // Re-run from scratch inside the authoritative IMMEDIATE write
                // transaction so revision mismatches, retired scopes, or corrupt
                // rows follow the exact canonical write-path error/certainty contract.
            }
        }

        reservation.begin(crate::ids::audit_event_id())?;
        let normalized =
            match self.normalize_wakes_for_recovery_in_scope(scope, budget, recovered_at) {
                Ok(normalized) => normalized,
                Err(error) => {
                    if super::persistence_certainty(&error)
                        == Some(super::PersistenceCertainty::DefinitelyNotCommitted)
                    {
                        MutationReservation::definitely_not_committed_all(std::slice::from_mut(
                            reservation,
                        ))?;
                    }
                    return Err(error);
                }
            };
        let facts = std::sync::Arc::new(IdentityMutationFacts {
            identity: normalized
                .scope_facts
                .identity
                .clone()
                .map(std::sync::Arc::new),
            state: normalized.scope_facts.state.clone(),
        });
        MutationReservation::committed_all(
            std::slice::from_mut(reservation),
            vec![KnownCommit::Metadata(facts)],
        )?;
        let known = MutationReservation::validate_group_known(std::slice::from_ref(reservation))?;
        MutationReservation::reconcile_all(std::slice::from_mut(reservation), known)?;
        Ok(normalized)
    }

    pub(crate) fn normalize_wakes_for_recovery_in_scope(
        &self,
        scope: &crate::runtime::resident_input_evidence::InputEvidenceScope,
        budget: &crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger,
        recovered_at: DateTime<Utc>,
    ) -> Result<ScopedTimerWakeRecovery> {
        self.db.transaction(|tx| {
            let cancelled = cancelled_timers_with_waits_tx(tx, &scope.agent_id)?;
            let mut cancelled_waits = Vec::new();
            for timer in &cancelled {
                cancelled_waits.extend(timer_cancellation_waits_tx(tx, timer)?);
            }
            let work = if cancelled_waits.is_empty() {
                None
            } else {
                use crate::runtime::resident_work::{WorkCaptureRequest, WorkFamily, WorkKey};
                let mut keys = super::work_snapshot::work_wait_write_keys_tx(tx, &cancelled_waits)?;
                keys.extend(cancelled_waits.iter().filter_map(|wait| {
                    wait.work_item_id
                        .as_ref()
                        .map(|id| WorkKey::new(WorkFamily::Work, id))
                }));
                let proof = super::work_snapshot::prepare_work_write_tx(tx, scope, &keys)?;
                let limits = budget.limits();
                let request = super::work_snapshot::WorkDomainLoadRequest {
                    capture: WorkCaptureRequest::current(),
                    record_limit: usize::try_from(limits.record_limit)?,
                    byte_limit: usize::try_from(limits.history_per_agent_bytes)?,
                };
                super::work_snapshot::preflight_work_write_snapshot_tx(tx, &proof, &request)?;
                Some((proof, request))
            };
            let proof = super::scheduling_snapshot::prepare_bootstrap_wake_normalization_tx(
                tx, scope, budget,
            )?;
            let input = read_timer_wake_normalization_tx(tx, &scope.agent_id)?;
            let proof = proof.observe_inputs_tx(tx, &input)?;
            let writes = normalize_timer_wakes_at_with_writes_tx(tx, input, recovered_at)?;
            let mut result = writes.result;
            settle_recovered_timer_waits_tx(tx, &cancelled, recovered_at, &mut result)?;
            let scheduling_ack = proof.finish_tx(tx, &writes.wake_pairs)?;
            let mut queue_entries = Vec::new();
            for id in &result.dropped_message_ids {
                let payload: String = tx.query_row(
                    "SELECT payload_json FROM queue_entries WHERE message_id=?1",
                    [id],
                    |r| r.get(0),
                )?;
                let record = decode_queue_entry_payload(&payload)?;
                anyhow::ensure!(
                    record.agent_id == scope.agent_id
                        && record.message_id == *id
                        && record.status == QueueEntryStatus::Dropped,
                    "timer recovery queue ACK mismatch"
                );
                queue_entries.push(record);
            }
            let scope_facts = super::context_inputs::ContextDurableRead::new(tx, &scope.agent_id)
                .scope_facts()?;
            anyhow::ensure!(
                scope_facts
                    .identity
                    .as_ref()
                    .is_some_and(
                        |identity| identity.incarnation == scope.identity_incarnation
                            && identity.status == AgentRegistryStatus::Active
                    ),
                "timer recovery identity changed inside transaction"
            );
            if let Some((proof, request)) = work {
                use crate::runtime::resident_work::{WorkFamily, WorkKey};
                let actual = result
                    .settled_wait_conditions
                    .iter()
                    .map(|wait| WorkKey::new(WorkFamily::Wait, &wait.id))
                    .chain(
                        result
                            .work_items
                            .iter()
                            .map(|work| WorkKey::new(WorkFamily::Work, &work.id)),
                    )
                    .collect();
                let state = scope_facts
                    .state
                    .as_deref()
                    .context("Timer recovery Work ACK missing State")?;
                // Bootstrap loads its first complete resident domains after this exact commit.
                super::work_snapshot::register_work_writes_tx(
                    tx,
                    &proof,
                    &actual,
                    &BTreeSet::new(),
                    state,
                    &request,
                )?;
            }
            Ok(ScopedTimerWakeRecovery {
                result,
                queue_entries,
                scope_facts,
                scheduling_ack,
            })
        })
    }

    pub fn fire(&self, command: &TimerFire) -> Result<TimerFireResult> {
        self.fire_with_wait(command, None)
    }

    pub(crate) fn fire_with_wait(
        &self,
        command: &TimerFire,
        fault: Option<crate::runtime_db::transitions::TransitionFaultPoint>,
    ) -> Result<TimerFireResult> {
        self.fire_with_wait_inner(command, fault, None)
            .map(|ack| ack.record)
    }

    #[cfg(test)]
    pub(crate) fn fire_with_wait_in_scope(
        &self,
        scope: &crate::runtime::resident_input_evidence::InputEvidenceScope,
        command: &TimerFire,
        work_request: &super::work_snapshot::WorkDomainLoadRequest,
        ledger: &crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger,
        fault: Option<crate::runtime_db::transitions::TransitionFaultPoint>,
    ) -> Result<super::input_evidence_writes::InputEvidenceCommit<TimerFireResult>> {
        let task_request = super::task_snapshot::TaskDomainLoadRequest {
            recovery_at: None,
            query: Default::default(),
            capture: crate::runtime::resident_task::TaskCaptureRequest::current(),
            record_limit: work_request.record_limit,
            byte_limit: work_request.byte_limit,
        };
        self.fire_with_wait_in_scope_with_task_request(
            scope,
            command,
            work_request,
            &task_request,
            ledger,
            fault,
        )
    }

    #[cfg(test)]
    pub(crate) fn fire_with_wait_in_scope_with_task_request(
        &self,
        scope: &crate::runtime::resident_input_evidence::InputEvidenceScope,
        command: &TimerFire,
        work_request: &super::work_snapshot::WorkDomainLoadRequest,
        task_request: &super::task_snapshot::TaskDomainLoadRequest,
        ledger: &crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger,
        fault: Option<crate::runtime_db::transitions::TransitionFaultPoint>,
    ) -> Result<super::input_evidence_writes::InputEvidenceCommit<TimerFireResult>> {
        self.fire_with_wait_inner(
            command,
            fault,
            Some((scope, work_request, task_request, ledger)),
        )
    }

    fn fire_with_wait_inner(
        &self,
        command: &TimerFire,
        fault: Option<crate::runtime_db::transitions::TransitionFaultPoint>,
        scoped_work: Option<(
            &crate::runtime::resident_input_evidence::InputEvidenceScope,
            &super::work_snapshot::WorkDomainLoadRequest,
            &super::task_snapshot::TaskDomainLoadRequest,
            &crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger,
        )>,
    ) -> Result<super::input_evidence_writes::InputEvidenceCommit<TimerFireResult>> {
        let context = RuntimeDbWriteContext::sync("timers.fire_with_wait", "timers");
        self.db.transaction_with_context(context, |tx| {
            self.fire_with_wait_tx(
                tx,
                command,
                fault,
                scoped_work,
                false,
                &mut WaitConditionWrites::default(),
                &mut Vec::new(),
                None,
            )
        })
    }

    /// Same original business kernel; the Prepared outer TX owns Work finalization.
    pub(crate) fn fire_with_wait_tx(
        &self,
        tx: &Transaction<'_>,
        command: &TimerFire,
        fault: Option<crate::runtime_db::transitions::TransitionFaultPoint>,
        scoped_work: Option<(
            &crate::runtime::resident_input_evidence::InputEvidenceScope,
            &super::work_snapshot::WorkDomainLoadRequest,
            &super::task_snapshot::TaskDomainLoadRequest,
            &crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger,
        )>,
        defer_work: bool,
        actual_wait_writes: &mut WaitConditionWrites,
        actual_audits: &mut Vec<AuditEvent>,
        mut memory: Option<&mut super::dispatch_memory::DispatchMemoryTransactionBudget>,
    ) -> Result<super::input_evidence_writes::InputEvidenceCommit<TimerFireResult>> {
        if let Some((scope, _, _, _)) = scoped_work {
            super::input_evidence_writes::validate_input_evidence_scope_tx(
                tx,
                scope,
                &command.expected.agent_id,
            )?;
        }
        if timer_tx(tx, &command.expected.id)?.as_ref() != Some(&command.expected)
            || command.expected.status != TimerStatus::Active
        {
            return Ok(super::input_evidence_writes::InputEvidenceCommit {
                current_read_writes: None,
                work_delta: None,
                task_delta: None,
                record: TimerFireResult {
                    advanced: false,
                    wake_created: false,
                    message: None,
                },
                input_delta: Default::default(),
                agent_state: None,
            });
        }
        if command.record.id != command.expected.id
            || command.record.agent_id != command.expected.agent_id
            || command.record.fire_count != command.expected.fire_count + 1
        {
            return Err(anyhow!("invalid timer fire transition"));
        }
        let pending = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM timer_wakes WHERE timer_id = ?1 AND status = 'pending')",
            [&command.record.id],
            |row| row.get::<_, bool>(0),
        )?;
        if pending {
            // The one-pending-wake guard silently suppressed this fire;
            // surface it so a stalled pending wake (for example while an
            // agent loop is dead) stays observable (#3607).
            let suppressed = tx
                .query_row(
                    "SELECT message_id, created_at FROM timer_wakes
                         WHERE timer_id = ?1 AND status = 'pending'",
                    [&command.record.id],
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
                )
                .optional()?;
            if let Some((pending_message_id, pending_created_at)) = suppressed {
                let pending_age_ms = chrono::DateTime::parse_from_rfc3339(&pending_created_at)
                    .ok()
                    .map(|created| {
                        (Utc::now() - created.with_timezone(&Utc))
                            .num_milliseconds()
                            .max(0)
                    })
                    .unwrap_or(0);
                let mut event = AuditEvent::legacy(
                    "timer_wake_suppressed",
                    serde_json::json!({
                        "timer_id": command.record.id,
                        "agent_id": command.record.agent_id,
                        "fire_count": command.record.fire_count,
                        "pending_message_id": pending_message_id,
                        "pending_age_ms": pending_age_ms,
                    }),
                );
                event.id = timer_suppression_event_id(&command.record)?;
                actual_audits.push(append_original_timer_audit_tx(
                    tx,
                    &command.record.agent_id,
                    &event,
                )?);
            }
            upsert_timer_tx(tx, &command.record)?;
            return Ok(super::input_evidence_writes::InputEvidenceCommit {
                current_read_writes: None,
                work_delta: None,
                task_delta: None,
                record: TimerFireResult {
                    advanced: true,
                    wake_created: false,
                    message: None,
                },
                input_delta: Default::default(),
                agent_state: None,
            });
        }
        let actual_agent_state = super::transitions::agent_state_tx(tx, &command.record.agent_id)?;
        if actual_agent_state.as_ref() != Some(&command.agent_state.0) {
            return Err(RuntimeStateTransitionConflict::concurrent_mutation(
                "agent_state",
                &command.record.agent_id,
            )
            .into());
        }
        if command.message.agent_id != command.record.agent_id
            || command.queue_entry.agent_id != command.record.agent_id
        {
            return Err(anyhow!("invalid timer wake message or queue entry"));
        }
        let mut scoped_writer = super::scoped_input_writes::ScopedInputWriter::new(
            tx,
            scoped_work.map(|(scope, _, _, _)| scope),
            None,
        );
        if scoped_work.is_some() {
            // A retried append cannot grant a same-name historical Message
            // to a Fresh successor or resurrect a pruned evidence ID, even
            // before predicting wait triggers.
            scoped_writer.validate_candidate_before_use(
                tx,
                crate::runtime::resident_input_evidence::InputEvidenceFamily::Message,
                &command.message.id,
            )?;
        }
        // Freeze the original reducer's possible Wait writes before it
        // changes any qualified body. Existing admission/no-match is empty.
        let predicted_wait = if let Some((scope, _, _, _)) = scoped_work.filter(|_| !defer_work) {
            super::transitions::predicted_trigger_wait_tx(
                tx,
                scope,
                &command.message,
                &command.queue_entry,
            )?
        } else {
            None
        };
        let work_proof = if let (Some((scope, _, _, _)), Some(wait)) = (scoped_work, predicted_wait)
        {
            let keys = super::work_snapshot::work_wait_write_keys_tx(tx, &[wait])?;
            Some(super::work_snapshot::prepare_work_write_tx(
                tx, scope, &keys,
            )?)
        } else {
            None
        };
        upsert_timer_tx(tx, &command.record)?;
        inject_fault(
            fault,
            crate::runtime_db::transitions::TransitionFaultPoint::AfterValidation,
        )?;
        let now = timestamp(command.queue_entry.updated_at);
        tx.execute(
            "INSERT INTO timer_wakes
                 (timer_id, message_id, fire_count, status, created_at, updated_at)
                 VALUES (?1, ?2, ?3, 'pending', ?4, ?4)",
            params![
                command.record.id,
                command.message.id,
                command.record.fire_count as i64,
                now
            ],
        )?;
        let wake = super::transitions::trigger_wait_and_enqueue_scoped_tx(
            tx,
            &mut scoped_writer,
            &command.message,
            &command.queue_entry,
        )?;
        if wake.message_inserted {
            insert_runtime_index_changes_tx(tx, &[RuntimeIndexChange::for_message(&wake.message)])?;
        }
        upsert_agent_state_tx(tx, &command.agent_state.1)?;
        actual_audits.extend(wake.audit_events);
        let wait_writes = wake.wait_writes;
        let result = TimerFireResult {
            advanced: true,
            wake_created: true,
            message: Some(wake.message),
        };
        let acknowledgement = if let Some((scope, work_request, task_request, ledger)) = scoped_work
        {
            let actual = committed_message_tx(tx, &scope.agent_id, &command.message.id)?;
            let facts = [
                super::input_evidence_snapshot::CanonicalInputEvidence::Message(clone_timer_body(
                    &actual,
                )?),
            ];
            let mut acknowledgement = super::input_evidence_writes::acknowledge_input_evidence_tx(
                tx,
                scope,
                TimerFireResult {
                    message: Some(actual),
                    ..result
                },
                &facts,
            )?;
            let actual = super::transitions::agent_state_tx(tx, &scope.agent_id)?
                .ok_or(rusqlite::Error::QueryReturnedNoRows)?;
            anyhow::ensure!(
                actual == command.agent_state.1,
                "timer fire State ACK differs from the committed wake projection"
            );
            if !defer_work && !wait_writes.wait_ids.is_empty() {
                let proof = work_proof
                    .as_ref()
                    .context("timer Wait writes omitted their original Work proof")?;
                let actual_keys = wait_writes
                    .wait_ids
                    .iter()
                    .map(|id| {
                        crate::runtime::resident_work::WorkKey::new(
                            crate::runtime::resident_work::WorkFamily::Wait,
                            id,
                        )
                    })
                    .collect();
                acknowledgement.work_delta = Some(
                    super::work_snapshot::register_work_writes_tx(
                        tx,
                        proof,
                        &actual_keys,
                        &Default::default(),
                        &actual,
                        work_request,
                    )?
                    .delta,
                );
            }
            let _ = (task_request, ledger, &mut memory);
            acknowledgement.agent_state = Some(super::transitions::AgentStateMutation {
                expected: Some(Box::new(clone_timer_body(&command.agent_state.0)?)),
                record: Box::new(actual),
            });
            acknowledgement
        } else {
            super::input_evidence_writes::InputEvidenceCommit {
                current_read_writes: None,
                work_delta: None,
                task_delta: None,
                record: result,
                input_delta: Default::default(),
                agent_state: None,
            }
        };
        actual_wait_writes.extend(wait_writes)?;
        inject_fault(
            fault,
            crate::runtime_db::transitions::TransitionFaultPoint::AfterCanonicalWrites,
        )?;
        Ok(acknowledgement)
    }

    pub fn cancel(&self, command: &TimerCancel) -> Result<TimerCancelResult> {
        self.db.transaction(|tx| self.cancel_tx(tx, command, None))
    }

    pub(crate) fn cancel_tx(
        &self,
        tx: &Transaction<'_>,
        command: &TimerCancel,
        scope: Option<&crate::runtime::resident_input_evidence::InputEvidenceScope>,
    ) -> Result<TimerCancelResult> {
        if let Some(scope) = scope {
            crate::runtime_db::input_evidence_writes::validate_input_evidence_scope_tx(
                tx,
                scope,
                &command.record.agent_id,
            )?;
        }
        if timer_tx(tx, &command.expected.id)?.as_ref() != Some(&command.expected)
            || !matches!(
                command.expected.status,
                TimerStatus::Active | TimerStatus::Paused | TimerStatus::Cancelled
            )
        {
            return Ok(TimerCancelResult {
                cancelled: false,
                dropped_message_id: None,
                cancelled_wait_condition_ids: Vec::new(),
                blocked_work_item_ids: Vec::new(),
                effects: PostCommitEffects::default(),
            });
        }
        if command.record.id != command.expected.id
            || command.record.agent_id != command.expected.agent_id
            || command.record.status != TimerStatus::Cancelled
            || command.record.fire_count != command.expected.fire_count
            || command.record.next_fire_at.is_some()
        {
            return Err(anyhow!("invalid timer cancellation transition"));
        }
        if let Some((expected, record)) = command.agent_state.as_ref() {
            let actual = projected_agent_state_on(tx, &record.id)?;
            if actual.as_ref() != Some(expected) {
                return Err(RuntimeStateTransitionConflict::concurrent_mutation(
                    "agent_state",
                    &record.id,
                )
                .into());
            }
        }
        if command.expected.status.is_live() {
            upsert_timer_updated_at_tx(tx, &command.record, command.cancelled_at)?;
        }
        let now = timestamp(command.cancelled_at);
        let message_id = tx
            .query_row(
                "SELECT message_id FROM timer_wakes WHERE timer_id = ?1 AND status = 'pending'",
                [&command.record.id],
                |row| row.get::<_, String>(0),
            )
            .optional()?;
        tx.execute(
            "UPDATE timer_wakes SET status = 'cancelled', updated_at = ?2, cancelled_at = ?2
             WHERE timer_id = ?1 AND status = 'pending'",
            params![command.record.id, now],
        )?;
        if let Some(message_id) = message_id.as_deref() {
            let payload = tx
                .query_row(
                    "SELECT payload_json FROM queue_entries WHERE message_id = ?1
                 AND status IN ('queued', 'interrupted')",
                    [message_id],
                    |row| row.get::<_, String>(0),
                )
                .optional()?;
            if let Some(payload) = payload {
                let mut entry = decode_queue_entry_payload(&payload)?;
                entry.status = QueueEntryStatus::Dropped;
                entry.updated_at = command.cancelled_at.max(entry.updated_at);
                upsert_queue_entry_tx(tx, &entry)?;
            }
        }
        if let Some((_, record)) = command.agent_state.as_ref() {
            upsert_agent_state_tx(tx, record)?;
        }
        let mut settlement = settle_cancelled_timer_waits_tx(
            tx,
            &command.record,
            command.cancelled_at,
            scope,
            false,
        )?;
        if command.expected.status.is_live() {
            let mut event = AuditEvent::legacy(
                "timer_cancelled",
                serde_json::json!({
                    "agent_id": command.record.agent_id,
                    "timer_id": command.record.id,
                }),
            );
            event.id = format!("audit:timer-cancelled:{}", command.record.id);
            event.created_at = command.cancelled_at;
            settlement.audit_events.push(append_original_timer_audit_tx(
                tx,
                &command.record.agent_id,
                &event,
            )?);
        }
        let notify_memory_index =
            !settlement.audit_events.is_empty() || !settlement.work_items.is_empty();
        let notify_scheduler = !settlement.wait_conditions.is_empty() || message_id.is_some();
        Ok(TimerCancelResult {
            cancelled: true,
            dropped_message_id: message_id,
            cancelled_wait_condition_ids: settlement
                .wait_conditions
                .into_iter()
                .map(|condition| condition.id)
                .collect(),
            blocked_work_item_ids: settlement
                .work_items
                .iter()
                .map(|work_item| work_item.id.clone())
                .collect(),
            effects: PostCommitEffects {
                work_items: settlement.work_items,
                audit_events: settlement
                    .audit_events
                    .into_iter()
                    .map(super::transitions::AuditEventAck::new)
                    .collect::<Result<_>>()?,
                wait_condition_writes: settlement.wait_writes,
                input_evidence_delta: settlement.input_delta,
                notify_memory_index,
                notify_scheduler,
                ..Default::default()
            },
        })
    }

    pub fn upsert(&self, record: &TimerRecord) -> Result<()> {
        self.db.transaction(|tx| upsert_timer_tx(tx, record))
    }

    pub fn latest(&self, timer_id: &str) -> Result<Option<TimerRecord>> {
        self.db.with_read(|connection| {
            let mut statement =
                connection.prepare("SELECT payload_json FROM timers WHERE timer_id = ?1")?;
            let mut rows = statement.query([timer_id])?;
            rows.next()?.map(timer_row).transpose()
        })
    }

    pub fn latest_all(&self) -> Result<Vec<TimerRecord>> {
        self.db.with_read(|connection| {
            let mut records = timer_list_on(
                &connection,
                "SELECT payload_json
             FROM timers
             ORDER BY updated_at DESC, created_at DESC, timer_id ASC",
                [],
            )?;
            records.reverse();
            Ok(records)
        })
    }

    pub fn recent(&self, limit: usize) -> Result<Vec<TimerRecord>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        self.db.with_read(|connection| {
            let mut records = timer_list_on(
                &connection,
                "SELECT payload_json
             FROM timers
             ORDER BY updated_at DESC, created_at DESC, timer_id ASC
             LIMIT ?1",
                [limit],
            )?;
            records.reverse();
            Ok(records)
        })
    }

    pub fn recent_for_agent(&self, agent_id: &str, limit: usize) -> Result<Vec<TimerRecord>> {
        self.db
            .with_read(|connection| recent_timers_for_agent(connection, agent_id, limit))
    }
}

pub(super) fn recent_timers_for_agent(
    connection: &Connection,
    agent_id: &str,
    limit: usize,
) -> Result<Vec<TimerRecord>> {
    filtered_timers_for_agent(
        connection,
        agent_id,
        limit,
        crate::types::RecordListStatus::All,
    )
}

pub(super) fn filtered_timers_for_agent(
    connection: &Connection,
    agent_id: &str,
    limit: usize,
    status: crate::types::RecordListStatus,
) -> Result<Vec<TimerRecord>> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    let limit = i64::try_from(limit).unwrap_or(i64::MAX);
    let predicate = match status {
        crate::types::RecordListStatus::All => "1",
        crate::types::RecordListStatus::Active => "status IN ('active', 'scheduled', 'paused')",
        crate::types::RecordListStatus::Terminal => "status IN ('completed', 'cancelled')",
    };
    let mut records = timer_list_on(
        connection,
        &format!(
            "SELECT payload_json FROM timers WHERE agent_id = ?1 AND {predicate}
         ORDER BY updated_at DESC, created_at DESC, timer_id ASC LIMIT ?2"
        ),
        params![agent_id, limit],
    )?;
    records.reverse();
    Ok(records)
}

#[derive(Default)]
struct TimerWaitCancellationSettlement {
    wait_writes: WaitConditionWrites,
    wait_conditions: Vec<WaitConditionRecord>,
    work_items: Vec<WorkItemRecord>,
    audit_events: Vec<AuditEvent>,
    input_delta: crate::runtime::resident_input_evidence::CommittedInputRegistration,
}

const TIMER_CANCELLATION_WAITS_SQL: &str =
    "SELECT w.payload_json, w.wait_condition_id FROM wait_conditions w
             WHERE w.agent_id = ?1 AND w.kind = 'timer' AND w.subject_ref = ?2
               AND w.status IN ('active', 'triggered')
               AND (w.status = 'active' OR (
                 NOT EXISTS(
                   SELECT 1 FROM queue_entries q
                   WHERE q.agent_id = w.agent_id AND q.message_id = w.trigger_message_id
                     AND q.status NOT IN ('queued', 'interrupted', 'dropped'))
                 AND NOT EXISTS(
                   SELECT 1 FROM turn_records t
                   WHERE t.agent_id = w.agent_id AND t.trigger_message_id = w.trigger_message_id)
                 AND NOT EXISTS(
                   SELECT 1 FROM execution_protocol_attempts a
                   WHERE a.agent_id = w.agent_id
                     AND (a.attempt_id = 'activation:message:' || w.trigger_message_id
                       OR json_extract(a.payload_json, '$.source_message_id') = w.trigger_message_id))))
         ORDER BY w.wait_condition_id";

pub(in crate::runtime_db) fn timer_suppression_event_id(timer: &TimerRecord) -> Result<String> {
    Ok(format!(
        "audit:timer-wake-suppressed:{}:{}",
        timer.id, timer.fire_count
    ))
}

fn timer_work_cancellation_event_id(work_id: &str, revision: u64) -> Result<String> {
    Ok(format!(
        "audit:timer-work-item-cancelled:{work_id}:{revision}"
    ))
}

// Run the same ownership predicate for native input/audit preflight and commit.
// A bound wait must match the canonical exact wait. An unbound wait may own a
// runnable WorkItem only if it is the sole unresolved dependency.
const TIMER_CANCELLATION_WORK_JOIN: &str = "JOIN work_items work ON work.agent_id=?1
       AND work.work_item_id=json_extract(selected.payload_json,'$.work_item_id')
     LEFT JOIN execution_protocol_work_items execution
       ON execution.agent_id=work.agent_id AND execution.work_item_id=work.work_item_id
     WHERE work.state='open' AND (
       (execution.lifecycle_state='waiting' AND
         json_extract(execution.payload_json,'$.state.wait.wait_id')=selected.wait_condition_id)
       OR ((execution.lifecycle_state='runnable' OR (?3 AND execution.work_item_id IS NULL))
         AND NOT EXISTS (
           SELECT 1 FROM wait_conditions other
           WHERE other.agent_id=work.agent_id AND other.work_item_id=work.work_item_id
             AND other.status IN ('active','triggered')
             AND other.wait_condition_id<>selected.wait_condition_id)))";

pub(in crate::runtime_db) fn visit_timer_cancellation_work_event_ids_tx(
    tx: &Transaction<'_>,
    timer: &TimerRecord,
    mut visit: impl FnMut(&str) -> Result<()>,
) -> Result<()> {
    let sql = format!(
        "SELECT work.work_item_id, work.revision
         FROM ({TIMER_CANCELLATION_WAITS_SQL}) selected
         {TIMER_CANCELLATION_WORK_JOIN}"
    );
    let mut statement = tx.prepare(&sql)?;
    let mut rows = statement.query(params![timer.agent_id, timer.id, false])?;
    while let Some(row) = rows.next()? {
        let revision = row
            .get::<_, u64>(1)?
            .checked_add(1)
            .context("work item revision overflow")?;
        let id = timer_work_cancellation_event_id(row.get_ref(0)?.as_str()?, revision)?;
        visit(&id)?;
    }
    Ok(())
}

pub(in crate::runtime_db) fn visit_timer_cancellation_work_ids_tx(
    tx: &Transaction<'_>,
    timer: &TimerRecord,
    mut visit: impl FnMut(&str) -> Result<()>,
) -> Result<()> {
    let sql = format!(
        "SELECT DISTINCT work.work_item_id
         FROM ({TIMER_CANCELLATION_WAITS_SQL}) selected
         {TIMER_CANCELLATION_WORK_JOIN}
         ORDER BY work.work_item_id"
    );
    let mut statement = tx.prepare(&sql)?;
    let mut rows = statement.query(params![timer.agent_id, timer.id, false])?;
    while let Some(row) = rows.next()? {
        visit(row.get_ref(0)?.as_str()?)?;
    }
    Ok(())
}

pub(in crate::runtime_db) fn visit_timer_cancellation_wait_ids_tx(
    tx: &Transaction<'_>,
    timer: &TimerRecord,
    mut visit: impl FnMut(&str) -> Result<()>,
) -> Result<()> {
    let mut statement = tx.prepare(TIMER_CANCELLATION_WAITS_SQL)?;
    let mut rows = statement.query(params![timer.agent_id, timer.id])?;
    while let Some(row) = rows.next()? {
        visit(row.get_ref(1)?.as_str()?)?;
    }
    Ok(())
}

pub(in crate::runtime_db) fn timer_cancellation_waits_tx(
    tx: &Transaction<'_>,
    timer: &TimerRecord,
) -> Result<Vec<WaitConditionRecord>> {
    let mut statement = tx.prepare(TIMER_CANCELLATION_WAITS_SQL)?;
    let mut rows = statement.query(params![timer.agent_id, timer.id])?;
    let mut records = Vec::new();
    while let Some(row) = rows.next()? {
        let payload = borrowed_sql_text(row, 0)?;
        reserve_source_vec_slot(&mut records)?;
        records.push(decode_wait_condition_payload(payload)?);
    }
    Ok(records)
}

fn append_original_timer_audit_tx(
    tx: &Transaction<'_>,
    agent: &str,
    event: &AuditEvent,
) -> Result<AuditEvent> {
    let (actual, _) = append_audit_event_tx(tx, Some(agent), event)?;
    Ok(actual)
}

fn settle_cancelled_timer_waits_tx(
    tx: &Transaction<'_>,
    timer: &TimerRecord,
    cancelled_at: DateTime<Utc>,
    scope: Option<&crate::runtime::resident_input_evidence::InputEvidenceScope>,
    before_execution_partition: bool,
) -> Result<TimerWaitCancellationSettlement> {
    use crate::domain::execution_protocol::{
        ExecutionProtocolCommand, ExecutionProtocolState, RegisterWorkItemExecution,
        SetWorkItemReadiness, WorkItemExecutionRecord, WorkItemExecutionState,
    };

    let conditions = timer_cancellation_waits_tx(tx, timer)?;
    let sql = format!(
        "SELECT selected.wait_condition_id, work.payload_json, execution.payload_json
         FROM ({TIMER_CANCELLATION_WAITS_SQL}) selected {TIMER_CANCELLATION_WORK_JOIN}"
    );
    let mut statement = tx.prepare(&sql)?;
    let mut rows = statement.query(params![
        timer.agent_id,
        timer.id,
        before_execution_partition
    ])?;
    let mut affected = std::collections::BTreeMap::new();
    while let Some(row) = rows.next()? {
        let work = serde_json::from_str::<WorkItemRecord>(row.get_ref(1)?.as_str()?)?;
        let execution = match row.get_ref(2)? {
            rusqlite::types::ValueRef::Null => None,
            payload => Some(serde_json::from_str::<WorkItemExecutionRecord>(
                payload.as_str()?,
            )?),
        };
        if let Some(execution) = &execution {
            anyhow::ensure!(
                execution.source_revision == work.revision,
                "WorkItem execution source revision {} does not match durable revision {} for {}",
                execution.source_revision,
                work.revision,
                work.id
            );
        }
        affected.insert(row.get::<_, String>(0)?, (work, execution));
    }
    let mut result = TimerWaitCancellationSettlement::default();
    for mut condition in conditions {
        let previous_status = condition.status.clone();
        condition.status = WaitConditionStatus::Cancelled;
        condition.updated_at = condition.updated_at.max(cancelled_at);
        condition.cancelled_at = Some(cancelled_at);
        let mut continuation = match condition.continuation.take() {
            Some(serde_json::Value::Object(fields)) => fields,
            Some(value) => {
                let mut fields = serde_json::Map::new();
                fields.insert("prior_continuation".into(), value);
                fields
            }
            None => serde_json::Map::new(),
        };
        continuation.insert("terminal_reason".into(), "timer_cancelled".into());
        continuation.remove("recheck_at");
        condition.continuation = Some(serde_json::Value::Object(continuation));
        let writes = upsert_wait_condition_with_writes_tx(tx, &condition)?;
        if writes.wait_ids.is_empty() {
            return Err(RuntimeStateTransitionConflict::concurrent_mutation(
                "timer_wait",
                &condition.id,
            )
            .into());
        }

        result.wait_writes.extend(writes)?;

        if let Some((mut work_item, execution)) = affected.remove(&condition.id) {
            let revision = work_item.revision;
            work_item.revision = revision
                .checked_add(1)
                .context("work item revision overflow")?;
            work_item.updated_at = work_item.updated_at.max(cancelled_at);
            let mutation = WorkItemMutation::Update {
                record: work_item.clone(),
                expected_revision: revision,
            };
            validate_work_item_mutation_tx(tx, &mutation)?;
            let generation = execution
                .as_ref()
                .map_or(revision, WorkItemExecutionRecord::generation)
                .checked_add(1)
                .context("work item generation overflow")?;
            let record = WorkItemExecutionRecord {
                source_revision: work_item.revision,
                state: WorkItemExecutionState::Paused {
                    generation,
                    reason: "timer_cancelled".into(),
                },
            };
            let bootstrap = execution
                .is_none()
                .then(|| ExecutionProtocolState::empty(&work_item.agent_id));
            let command = if let Some(execution) = execution {
                ExecutionProtocolCommand::SetWorkItemReadiness(Box::new(SetWorkItemReadiness {
                    command_id: format!("timer_cancel:{}", condition.id),
                    work_item_id: work_item.id.clone(),
                    expected: execution,
                    record,
                }))
            } else {
                ExecutionProtocolCommand::RegisterWorkItem(Box::new(RegisterWorkItemExecution {
                    work_item_id: work_item.id.clone(),
                    record,
                }))
            };
            let prepared = execution_protocol_repository::validate_execution_commands_tx(
                tx,
                &work_item.agent_id,
                bootstrap.as_ref(),
                std::slice::from_ref(&command),
                std::slice::from_ref(&mutation),
                std::slice::from_ref(&condition),
                &[],
            )?;
            apply_work_item_mutation_tx(tx, &mutation)?;
            let delta = execution_protocol_repository::acknowledge_persisted_work_executions_tx(
                tx, prepared, scope,
            )?;
            crate::runtime_db::input_evidence_writes::merge_input_evidence_delta(
                &mut result.input_delta,
                delta,
            )?;
            let mut event = AuditEvent::typed(
                RuntimeEventKind::WorkItemWritten,
                &WorkItemLifecycleAuditEvent::from_work_item("timer_cancelled", &work_item),
            )?;
            event.id = timer_work_cancellation_event_id(&work_item.id, work_item.revision)?;
            event.created_at = cancelled_at;
            event.data["timer_id"] = serde_json::json!(timer.id);
            event.data["wait_condition_id"] = serde_json::json!(condition.id);
            event.data["expected_revision"] = serde_json::json!(revision);
            result
                .audit_events
                .push(append_original_timer_audit_tx(tx, &timer.agent_id, &event)?);
            insert_runtime_index_changes_tx(
                tx,
                &[RuntimeIndexChange {
                    agent_id: work_item.agent_id.clone(),
                    source_kind: "work_item".into(),
                    source_id: work_item.id.clone(),
                    source_ref: format!("work_item:{}", work_item.id),
                    operation: crate::runtime_db::RuntimeIndexOperation::Upsert,
                    source_updated_at: Some(cancelled_at),
                    reason: "timer_cancelled".into(),
                }],
            )?;
            result.work_items.push(work_item);
        }
        let mut event = AuditEvent::legacy(
            "wait_condition_cancelled",
            serde_json::json!({
                "agent_id": timer.agent_id,
                "timer_id": timer.id,
                "wait_condition_id": condition.id,
                "work_item_id": condition.work_item_id,
                "reason": "timer_cancelled",
                "previous_status": previous_status,
                "trigger_message_id": condition.trigger_message_id,
                "triggered_at": condition.triggered_at,
                "admitted": false,
            }),
        );
        event.id = format!("audit:timer-wait-cancelled:{}", condition.id);
        event.created_at = cancelled_at;
        result
            .audit_events
            .push(append_original_timer_audit_tx(tx, &timer.agent_id, &event)?);
        result.wait_conditions.push(condition);
    }
    Ok(result)
}

impl TurnRecordRepository<'_> {
    pub fn upsert(&self, record: &TurnRecord) -> Result<()> {
        self.db
            .transaction_with_context(TURN_RECORDS_UPSERT, |tx| upsert_turn_record_tx(tx, record))
    }

    pub fn upsert_committed(&self, record: &TurnRecord) -> Result<CommittedTurnRecord> {
        self.db.transaction_with_context(TURN_RECORDS_UPSERT, |tx| {
            upsert_turn_record_tx(tx, record)?;
            committed_turn_record_tx(tx, &record.agent_id, &record.turn_id)
        })
    }

    pub fn by_id(&self, agent_id: Option<&str>, turn_id: &str) -> Result<Option<TurnRecord>> {
        self.db
            .with_read(|connection| context_turn_by_id_on(&connection, agent_id, turn_id))
    }

    pub fn recent_for_agent(&self, agent_id: &str, limit: usize) -> Result<Vec<TurnRecord>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        self.db
            .with_read(|connection| context_recent_turns_on(&connection, agent_id, limit))
    }

    #[cfg(test)]
    pub(crate) fn recent_for_agent_for_preparation(
        &self,
        agent_id: &str,
        limit: usize,
    ) -> Result<Vec<TurnRecord>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        self.db
            .read_for_preparation(|tx| context_recent_turns_on(tx, agent_id, limit))
    }

    pub fn recent_for_owner(
        &self,
        agent_id: &str,
        owner: &crate::types::TurnOwner,
        limit: usize,
    ) -> Result<Vec<TurnRecord>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        self.db
            .with_read(|connection| context_owner_turns_on(&connection, agent_id, owner, limit))
    }

    pub fn recent(&self, limit: usize) -> Result<Vec<TurnRecord>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        self.db.with_read(|connection| {
            let mut statement = connection.prepare(
                "SELECT payload_json
             FROM turn_records
             ORDER BY turn_index DESC, created_at DESC, turn_id ASC
             LIMIT ?1",
            )?;
            let rows = statement.query_map([limit], |row| row.get::<_, String>(0))?;
            let mut records = rows
                .map(|row| decode_turn_record_payload(&row?))
                .collect::<Result<Vec<_>>>()?;
            records.reverse();
            Ok(records)
        })
    }
}

impl MessageRepository<'_> {
    pub fn upsert(&self, message: &MessageEnvelope) -> Result<()> {
        self.upsert_committed(message).map(|_| ())
    }

    pub fn upsert_committed(&self, message: &MessageEnvelope) -> Result<MessageEnvelope> {
        self.db.transaction_with_context(MESSAGES_UPSERT, |tx| {
            upsert_message_tx(tx, message)?;
            committed_message_tx(tx, &message.agent_id, &message.id)
        })
    }

    pub fn append_with_index_changes(
        &self,
        message: &MessageEnvelope,
        changes: &[RuntimeIndexChange],
    ) -> Result<MessageEnvelope> {
        self.db.transaction_with_context(MESSAGES_APPEND, |tx| {
            let (appended, inserted) = append_message_tx(tx, message)?;
            if inserted {
                insert_runtime_index_changes_tx(tx, changes)?;
            }
            committed_message_tx(tx, &appended.agent_id, &appended.id)
        })
    }

    pub fn upsert_with_index_changes(
        &self,
        message: &MessageEnvelope,
        changes: &[RuntimeIndexChange],
    ) -> Result<()> {
        self.upsert_with_index_changes_committed(message, changes)
            .map(|_| ())
    }

    pub fn upsert_with_index_changes_committed(
        &self,
        message: &MessageEnvelope,
        changes: &[RuntimeIndexChange],
    ) -> Result<MessageEnvelope> {
        self.db.transaction_with_context(MESSAGES_UPSERT, |tx| {
            upsert_message_tx(tx, message)?;
            insert_runtime_index_changes_tx(tx, changes)?;
            committed_message_tx(tx, &message.agent_id, &message.id)
        })
    }

    pub fn upsert_many(&self, messages: &[MessageEnvelope]) -> Result<()> {
        self.upsert_many_committed(messages).map(|_| ())
    }

    pub fn upsert_many_committed(
        &self,
        messages: &[MessageEnvelope],
    ) -> Result<Vec<MessageEnvelope>> {
        self.db.transaction_with_context(MESSAGES_UPSERT, |tx| {
            for message in messages {
                upsert_message_tx(tx, message)?;
            }
            let mut seen = std::collections::BTreeSet::new();
            messages
                .iter()
                .filter(|message| seen.insert((&message.agent_id, &message.id)))
                .map(|message| committed_message_tx(tx, &message.agent_id, &message.id))
                .collect()
        })
    }

    pub fn recent(&self, agent_id: Option<&str>, limit: usize) -> Result<Vec<MessageEnvelope>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        self.db.with_read(|connection| {
            let mut records = if let Some(agent_id) = agent_id {
                let mut statement = connection.prepare(
                    "SELECT payload_json
                 FROM messages
                 WHERE agent_id = ?1
                 ORDER BY message_seq IS NULL ASC, message_seq DESC, created_at DESC, message_id ASC
                 LIMIT ?2",
                )?;
                let rows =
                    statement.query_map(params![agent_id, limit], |row| row.get::<_, String>(0))?;
                rows.map(|row| decode_message_payload(&row?))
                    .collect::<Result<Vec<_>>>()?
            } else {
                let mut statement = connection.prepare(
                    "SELECT payload_json
                 FROM messages
                 ORDER BY message_seq IS NULL ASC, message_seq DESC, created_at DESC, message_id ASC
                 LIMIT ?1",
                )?;
                let rows = statement.query_map([limit], |row| row.get::<_, String>(0))?;
                rows.map(|row| decode_message_payload(&row?))
                    .collect::<Result<Vec<_>>>()?
            };
            records.reverse();
            Ok(records)
        })
    }

    pub fn from(
        &self,
        agent_id: Option<&str>,
        offset: usize,
        limit: usize,
    ) -> Result<Vec<MessageEnvelope>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let offset = i64::try_from(offset).unwrap_or(i64::MAX);
        self.db.with_read(|connection| {
            let mut records = if let Some(agent_id) = agent_id {
                let mut statement = connection.prepare(
                    "SELECT payload_json
                 FROM messages
                 WHERE agent_id = ?1
                 ORDER BY message_seq IS NULL DESC, message_seq ASC, created_at ASC, message_id ASC
                 LIMIT -1 OFFSET ?2",
                )?;
                let rows = statement
                    .query_map(params![agent_id, offset], |row| row.get::<_, String>(0))?;
                rows.map(|row| decode_message_payload(&row?))
                    .collect::<Result<Vec<_>>>()?
            } else {
                let mut statement = connection.prepare(
                    "SELECT payload_json
                 FROM messages
                 ORDER BY message_seq IS NULL DESC, message_seq ASC, created_at ASC, message_id ASC
                 LIMIT -1 OFFSET ?1",
                )?;
                let rows = statement.query_map([offset], |row| row.get::<_, String>(0))?;
                rows.map(|row| decode_message_payload(&row?))
                    .collect::<Result<Vec<_>>>()?
            };
            if records.len() > limit {
                records.drain(0..(records.len() - limit));
            }
            Ok(records)
        })
    }

    pub fn supervised_invocation_sources(
        &self,
        child_agent_id: &str,
        task_id: &str,
    ) -> Result<Vec<MessageEnvelope>> {
        self.db.with_read(|connection| {
            let mut statement = connection.prepare(
                "SELECT payload_json
             FROM messages
             WHERE agent_id = ?1
               AND json_extract(payload_json, '$.origin.kind') = 'task'
               AND json_extract(payload_json, '$.origin.task_id') = ?2
             LIMIT 2",
            )?;
            let rows = statement.query_map(params![child_agent_id, task_id], |row| {
                row.get::<_, String>(0)
            })?;
            rows.map(|row| decode_message_payload(&row?)).collect()
        })
    }

    pub fn all(&self, agent_id: Option<&str>) -> Result<Vec<MessageEnvelope>> {
        self.db.with_read(|connection| {
            if let Some(agent_id) = agent_id {
                let mut statement = connection.prepare(
                    "SELECT payload_json
                 FROM messages
                 WHERE agent_id = ?1
                 ORDER BY message_seq IS NULL DESC, message_seq ASC, created_at ASC, message_id ASC",
                )?;
                let rows = statement.query_map([agent_id], |row| row.get::<_, String>(0))?;
                rows.map(|row| decode_message_payload(&row?)).collect()
            } else {
                let mut statement = connection.prepare(
                    "SELECT payload_json
                 FROM messages
                 ORDER BY message_seq IS NULL DESC, message_seq ASC, created_at ASC, message_id ASC",
                )?;
                let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
                rows.map(|row| decode_message_payload(&row?)).collect()
            }
        })
    }

    pub fn all_values(&self, agent_id: Option<&str>) -> Result<Vec<serde_json::Value>> {
        self.all(agent_id)?
            .into_iter()
            .map(|message| serde_json::to_value(message).map_err(Into::into))
            .collect()
    }

    pub fn by_id(
        &self,
        agent_id: Option<&str>,
        message_id: &str,
    ) -> Result<Option<MessageEnvelope>> {
        self.db
            .with_read(|connection| context_message_by_id_on(&connection, agent_id, message_id))
    }

    /// Loads the newest trusted operator input for `agent_id` (or for any
    /// agent when `agent_id` is `None`) without materializing full history.
    ///
    /// Predicates and ordering must stay equivalent to the in-memory
    /// `latest_trusted_operator_input` selection in `context` and to the
    /// `idx_messages_agent_trusted_operator` partial index.
    pub fn latest_trusted_operator(
        &self,
        agent_id: Option<&str>,
    ) -> Result<Option<MessageEnvelope>> {
        self.db
            .with_read(|connection| latest_trusted_operator_on(&connection, agent_id))
    }

    pub fn for_turn(
        &self,
        agent_id: &str,
        turn_id: &str,
        source_message_id: Option<&str>,
    ) -> Result<Vec<MessageEnvelope>> {
        self.db.with_read(|connection| {
            let mut records = if let Some(source_message_id) = source_message_id {
                let mut statement = connection.prepare(
                    "SELECT payload_json
                 FROM messages
                 WHERE agent_id = ?1
                   AND (turn_id = ?2 OR message_id = ?3)
                 ORDER BY message_seq IS NULL DESC,
                          message_seq ASC,
                          created_at ASC,
                          message_id ASC",
                )?;
                let records = statement
                    .query_map(params![agent_id, turn_id, source_message_id], |row| {
                        row.get::<_, String>(0)
                    })?
                    .map(|row| decode_message_payload(&row?))
                    .collect::<Result<Vec<_>>>()?;
                records
            } else {
                let mut statement = connection.prepare(
                    "SELECT payload_json
                 FROM messages
                 WHERE agent_id = ?1 AND turn_id = ?2
                 ORDER BY message_seq IS NULL DESC,
                          message_seq ASC,
                          created_at ASC,
                          message_id ASC",
                )?;
                let records = statement
                    .query_map(params![agent_id, turn_id], |row| row.get::<_, String>(0))?
                    .map(|row| decode_message_payload(&row?))
                    .collect::<Result<Vec<_>>>()?;
                records
            };
            records.dedup_by(|left, right| left.id == right.id);
            Ok(records)
        })
    }

    pub fn count(&self, agent_id: Option<&str>) -> Result<usize> {
        self.db
            .with_read(|connection| Self::count_on(&connection, agent_id))
    }

    #[cfg(all(test, any(holon_lib_test_shard = "b", holon_lib_test_shard = "core-b")))]
    pub(crate) fn count_for_preparation(&self, agent_id: Option<&str>) -> Result<usize> {
        self.db
            .read_for_preparation(|tx| Self::count_on(tx, agent_id))
    }

    fn count_on(connection: &Connection, agent_id: Option<&str>) -> Result<usize> {
        let count: i64 = if let Some(agent_id) = agent_id {
            connection.query_row(
                "SELECT COUNT(*) FROM messages WHERE agent_id = ?1",
                [agent_id],
                |row| row.get(0),
            )?
        } else {
            connection.query_row("SELECT COUNT(*) FROM messages", [], |row| row.get(0))?
        };
        Ok(usize::try_from(count).unwrap_or(usize::MAX))
    }

    pub fn max_message_seq(&self, agent_id: Option<&str>) -> Result<u64> {
        self.db.with_read(|connection| {
            let max_seq: Option<i64> = if let Some(agent_id) = agent_id {
                connection.query_row(
                    "SELECT MAX(message_seq) FROM messages WHERE agent_id = ?1",
                    [agent_id],
                    |row| row.get(0),
                )?
            } else {
                connection.query_row("SELECT MAX(message_seq) FROM messages", [], |row| {
                    row.get(0)
                })?
            };
            Ok(max_seq.unwrap_or_default().max(0) as u64)
        })
    }
}

impl TranscriptRepository<'_> {
    pub fn upsert(&self, entry: &TranscriptEntry) -> Result<()> {
        self.upsert_committed(entry).map(|_| ())
    }

    pub fn upsert_committed(&self, entry: &TranscriptEntry) -> Result<TranscriptEntry> {
        self.db.transaction_with_context(TRANSCRIPTS_UPSERT, |tx| {
            upsert_transcript_entry_tx(tx, entry)?;
            committed_transcript_tx(tx, &entry.agent_id, &entry.id)
        })
    }

    pub fn append(&self, entry: &TranscriptEntry) -> Result<TranscriptEntry> {
        self.db.transaction_with_context(TRANSCRIPTS_APPEND, |tx| {
            append_transcript_entry_tx(tx, entry)?;
            committed_transcript_tx(tx, &entry.agent_id, &entry.id)
        })
    }

    pub fn upsert_many(&self, entries: &[TranscriptEntry]) -> Result<()> {
        self.upsert_many_committed(entries).map(|_| ())
    }

    pub fn upsert_many_committed(
        &self,
        entries: &[TranscriptEntry],
    ) -> Result<Vec<TranscriptEntry>> {
        self.db.transaction_with_context(TRANSCRIPTS_UPSERT, |tx| {
            for entry in entries {
                upsert_transcript_entry_tx(tx, entry)?;
            }
            let mut seen = std::collections::BTreeSet::new();
            entries
                .iter()
                .filter(|entry| seen.insert((&entry.agent_id, &entry.id)))
                .map(|entry| committed_transcript_tx(tx, &entry.agent_id, &entry.id))
                .collect()
        })
    }

    pub fn recent(&self, agent_id: Option<&str>, limit: usize) -> Result<Vec<TranscriptEntry>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        self.db
            .with_read(|connection| context_recent_transcript_on(&connection, agent_id, limit))
    }

    pub fn all(&self, agent_id: Option<&str>) -> Result<Vec<TranscriptEntry>> {
        self.db.with_read(|connection| {
            if let Some(agent_id) = agent_id {
                let mut statement = connection.prepare(
                    "SELECT payload_json
                 FROM transcript_entries
                 WHERE agent_id = ?1
                 ORDER BY COALESCE(transcript_seq, 9223372036854775807) ASC, created_at ASC, evidence_id ASC",
                )?;
                let rows = statement.query_map([agent_id], |row| row.get::<_, String>(0))?;
                rows.map(|row| decode_transcript_entry_payload(&row?))
                    .collect()
            } else {
                let mut statement = connection.prepare(
                    "SELECT payload_json
                 FROM transcript_entries
                 ORDER BY COALESCE(transcript_seq, 9223372036854775807) ASC, created_at ASC, evidence_id ASC",
                )?;
                let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
                rows.map(|row| decode_transcript_entry_payload(&row?))
                    .collect()
            }
        })
    }

    pub fn for_turn_ids(
        &self,
        agent_id: &str,
        turn_ids: &[String],
    ) -> Result<Vec<TranscriptEntry>> {
        if turn_ids.is_empty() {
            return Ok(Vec::new());
        }
        self.db.with_read(|connection| {
            context_transcript_for_turns_on(&connection, agent_id, turn_ids)
        })
    }

    pub fn by_id(&self, agent_id: Option<&str>, entry_id: &str) -> Result<Option<TranscriptEntry>> {
        self.db
            .with_read(|connection| context_transcript_by_id_on(&connection, agent_id, entry_id))
    }

    pub fn max_transcript_seq(&self, agent_id: Option<&str>) -> Result<u64> {
        self.db.with_read(|connection| {
            let max_seq: Option<i64> = if let Some(agent_id) = agent_id {
                connection.query_row(
                    "SELECT MAX(transcript_seq) FROM transcript_entries WHERE agent_id = ?1",
                    [agent_id],
                    |row| row.get(0),
                )?
            } else {
                connection.query_row(
                    "SELECT MAX(transcript_seq) FROM transcript_entries",
                    [],
                    |row| row.get(0),
                )?
            };
            Ok(max_seq.unwrap_or_default().max(0) as u64)
        })
    }
}

impl EvidenceRepository<'_> {
    pub fn append_message(&self, message: &MessageEnvelope) -> Result<()> {
        self.append_message_committed(message).map(|_| ())
    }

    pub fn append_message_committed(&self, message: &MessageEnvelope) -> Result<MessageEnvelope> {
        self.db.transaction_with_context(MESSAGES_APPEND, |tx| {
            insert_message_evidence_tx(tx, message)?;
            committed_message_tx(tx, &message.agent_id, &message.id)
        })
    }

    pub fn append_transcript_entry(&self, entry: &TranscriptEntry) -> Result<()> {
        self.append_transcript_entry_committed(entry).map(|_| ())
    }

    pub fn append_transcript_entry_committed(
        &self,
        entry: &TranscriptEntry,
    ) -> Result<TranscriptEntry> {
        self.db.transaction_with_context(TRANSCRIPTS_APPEND, |tx| {
            insert_transcript_evidence_tx(tx, entry)?;
            committed_transcript_tx(tx, &entry.agent_id, &entry.id)
        })
    }

    pub fn append_tool_execution(&self, record: &ToolExecutionRecord) -> Result<()> {
        self.append_tool_execution_committed(record).map(|_| ())
    }

    pub fn append_tool_execution_committed(
        &self,
        record: &ToolExecutionRecord,
    ) -> Result<ToolExecutionRecord> {
        let context = RuntimeDbWriteContext::sync("tool_executions.append", "tool_executions");
        self.db.transaction_with_context(context, |tx| {
            insert_tool_evidence_tx(tx, record)?;
            committed_tool_tx(tx, &record.agent_id, &record.id)
        })
    }

    pub fn append_tool_execution_with_index_changes(
        &self,
        record: &ToolExecutionRecord,
        changes: &[RuntimeIndexChange],
    ) -> Result<()> {
        self.append_tool_execution_with_index_changes_committed(record, changes)
            .map(|_| ())
    }

    pub fn append_tool_execution_with_index_changes_committed(
        &self,
        record: &ToolExecutionRecord,
        changes: &[RuntimeIndexChange],
    ) -> Result<ToolExecutionRecord> {
        let context = RuntimeDbWriteContext::sync("tool_executions.append", "tool_executions");
        self.db.transaction_with_context(context, |tx| {
            insert_tool_evidence_tx(tx, record)?;
            insert_runtime_index_changes_tx(tx, changes)?;
            committed_tool_tx(tx, &record.agent_id, &record.id)
        })
    }

    pub fn append_brief(&self, brief: &BriefRecord) -> Result<()> {
        self.append_brief_committed(brief).map(|_| ())
    }

    pub fn append_brief_committed(&self, brief: &BriefRecord) -> Result<BriefRecord> {
        self.db.transaction_with_context(BRIEFS_APPEND, |tx| {
            insert_brief_evidence_tx(tx, brief)?;
            committed_brief_tx(tx, &brief.agent_id, &brief.id)
        })
    }

    pub fn append_brief_with_index_changes(
        &self,
        brief: &BriefRecord,
        changes: &[RuntimeIndexChange],
    ) -> Result<()> {
        self.append_brief_with_index_changes_committed(brief, changes)
            .map(|_| ())
    }

    pub fn append_brief_with_index_changes_committed(
        &self,
        brief: &BriefRecord,
        changes: &[RuntimeIndexChange],
    ) -> Result<BriefRecord> {
        self.db.transaction_with_context(BRIEFS_APPEND, |tx| {
            insert_brief_evidence_tx(tx, brief)?;
            insert_runtime_index_changes_tx(tx, changes)?;
            committed_brief_tx(tx, &brief.agent_id, &brief.id)
        })
    }

    /// Single-transaction Brief publication: audit event sequence
    /// allocation, the `brief_created` event, the Brief record, and its
    /// immutable `created_event_seq` linkage commit together.
    pub fn append_brief_with_created_event(
        &self,
        agent_id: Option<&str>,
        brief: &BriefRecord,
        event: &crate::types::AuditEvent,
        changes: &[RuntimeIndexChange],
    ) -> Result<crate::runtime_db::evidence::BriefCreatedCommit> {
        self.db.transaction_with_context(BRIEFS_APPEND, |tx| {
            append_brief_with_created_event_tx(tx, agent_id, brief, event, changes)
        })
    }

    pub fn append_delivery_summary(&self, record: &DeliverySummaryRecord) -> Result<()> {
        let outcome = self.db.transaction_with_context(
            RuntimeDbWriteContext::sync("delivery_summaries.append", "delivery_summaries"),
            |tx| insert_delivery_summary_evidence_tx(tx, record),
        );
        // An uncertain commit also requires the next compatibility read to
        // reload. The write may have moved an existing ID to another WorkItem.
        self.db.writer.bump_delivery_summary_generation();
        outcome
    }

    pub(crate) fn delivery_summary_generation(&self) -> u64 {
        self.db.writer.delivery_summary_generation()
    }

    pub fn query(&self, kind: EvidenceKind, query: EvidenceQuery<'_>) -> Result<Vec<EvidenceRow>> {
        if query.limit == 0 {
            return Ok(Vec::new());
        }
        self.db
            .with_read(|connection| holon_storage::evidence::query_in(connection, kind, query))
    }

    pub fn recent_payloads(
        &self,
        kind: EvidenceKind,
        agent_id: &str,
        limit: usize,
    ) -> Result<Vec<EvidencePayloadRow>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        self.db
            .with_read(|connection| context_recent_evidence_on(&connection, kind, agent_id, limit))
    }

    fn payloads_for_turn(
        &self,
        kind: EvidenceKind,
        agent_id: &str,
        turn_id: &str,
    ) -> Result<Vec<EvidencePayloadRow>> {
        self.db.with_read(|connection| {
            holon_storage::evidence::payloads_for_turn_in(connection, kind, agent_id, turn_id)
        })
    }

    pub fn payload_by_id(
        &self,
        kind: EvidenceKind,
        agent_id: &str,
        evidence_id: &str,
    ) -> Result<Option<EvidencePayloadRow>> {
        self.db.with_read(|connection| {
            context_evidence_by_id_on(&connection, kind, agent_id, evidence_id)
        })
    }

    pub fn payloads_by_ids(
        &self,
        kind: EvidenceKind,
        agent_id: &str,
        evidence_ids: &[String],
    ) -> Result<Vec<EvidencePayloadRow>> {
        if evidence_ids.is_empty() {
            return Ok(Vec::new());
        }
        self.db.with_read(|connection| {
            holon_storage::evidence::payloads_by_ids_in(connection, kind, agent_id, evidence_ids)
        })
    }

    pub fn recent_briefs(&self, agent_id: &str, limit: usize) -> Result<Vec<BriefRecord>> {
        let payloads = self.recent_payloads(EvidenceKind::Brief, agent_id, limit)?;
        let mut records = Vec::new();
        for row in payloads {
            reserve_source_vec_slot(&mut records)?;
            records.push(serde_json::from_str(&row.payload_json)?);
        }
        Ok(records)
    }

    pub fn briefs_for_turn(&self, agent_id: &str, turn_id: &str) -> Result<Vec<BriefRecord>> {
        self.payloads_for_turn(EvidenceKind::Brief, agent_id, turn_id)?
            .into_iter()
            .map(|row| serde_json::from_str(&row.payload_json).map_err(Into::into))
            .collect()
    }

    pub fn brief_by_id(&self, agent_id: &str, brief_id: &str) -> Result<Option<BriefRecord>> {
        self.payload_by_id(EvidenceKind::Brief, agent_id, brief_id)?
            .map(|row| serde_json::from_str(&row.payload_json).map_err(Into::into))
            .transpose()
    }

    pub fn briefs_by_ids(&self, agent_id: &str, brief_ids: &[String]) -> Result<Vec<BriefRecord>> {
        self.payloads_by_ids(EvidenceKind::Brief, agent_id, brief_ids)?
            .into_iter()
            .map(|row| serde_json::from_str(&row.payload_json).map_err(Into::into))
            .collect()
    }

    pub fn recent_tool_executions(
        &self,
        agent_id: &str,
        limit: usize,
    ) -> Result<Vec<ToolExecutionRecord>> {
        self.recent_payloads(EvidenceKind::ToolExecution, agent_id, limit)?
            .into_iter()
            .map(|row| serde_json::from_str(&row.payload_json).map_err(Into::into))
            .collect()
    }

    pub fn tool_executions_for_turn(
        &self,
        agent_id: &str,
        turn_id: &str,
    ) -> Result<Vec<ToolExecutionRecord>> {
        self.payloads_for_turn(EvidenceKind::ToolExecution, agent_id, turn_id)?
            .into_iter()
            .map(|row| serde_json::from_str(&row.payload_json).map_err(Into::into))
            .collect()
    }

    pub fn tool_executions_by_ids(
        &self,
        agent_id: &str,
        tool_ids: &[String],
    ) -> Result<Vec<ToolExecutionRecord>> {
        self.payloads_by_ids(EvidenceKind::ToolExecution, agent_id, tool_ids)?
            .into_iter()
            .map(|row| serde_json::from_str(&row.payload_json).map_err(Into::into))
            .collect()
    }

    pub fn tool_execution_by_id(
        &self,
        agent_id: &str,
        tool_id: &str,
    ) -> Result<Option<ToolExecutionRecord>> {
        self.payload_by_id(EvidenceKind::ToolExecution, agent_id, tool_id)?
            .map(|row| serde_json::from_str(&row.payload_json).map_err(Into::into))
            .transpose()
    }

    pub fn recent_delivery_summaries(
        &self,
        agent_id: &str,
        limit: usize,
    ) -> Result<Vec<DeliverySummaryRecord>> {
        self.recent_payloads(EvidenceKind::DeliverySummary, agent_id, limit)?
            .into_iter()
            .map(|row| serde_json::from_str(&row.payload_json).map_err(Into::into))
            .collect()
    }

    pub fn latest_delivery_summary(
        &self,
        agent_id: &str,
        work_item_id: &str,
    ) -> Result<Option<DeliverySummaryRecord>> {
        self.db.with_read(|connection| {
            let payload = connection
                .query_row(
                    "SELECT payload_json
                 FROM delivery_summaries
                 WHERE agent_id = ?1 AND work_item_id = ?2
                 ORDER BY created_at DESC, evidence_id DESC
                 LIMIT 1",
                    params![agent_id, work_item_id],
                    |row| row.get::<_, String>(0),
                )
                .optional()?;
            payload
                .map(|payload| serde_json::from_str(&payload).map_err(Into::into))
                .transpose()
        })
    }

    pub fn count_briefs(&self, agent_id: &str) -> Result<usize> {
        self.db.with_read(|connection| {
            let count: i64 = connection.query_row(
                "SELECT COUNT(*) FROM briefs WHERE agent_id = ?1",
                [agent_id],
                |row| row.get(0),
            )?;
            Ok(usize::try_from(count).unwrap_or(usize::MAX))
        })
    }
}

fn retiring_audit_identity(
    connection: &Connection,
    scope: &crate::runtime::resident_input_evidence::InputEvidenceScope,
) -> Result<bool> {
    let mut statement = connection.prepare(
        "SELECT COALESCE(json_extract(payload_json,'$.incarnation'),1),
         status,json_extract(payload_json,'$.status')
         FROM agent_identities WHERE agent_id=?1",
    )?;
    let mut rows = statement.query([&scope.agent_id])?;
    let row = rows.next()?.context("retiring Audit identity is missing")?;
    let incarnation: i64 = row.get(0)?;
    let status = row.get_ref(1)?.as_str()?;
    let payload_status = row.get_ref(2)?.as_str()?;
    anyhow::ensure!(
        u64::try_from(incarnation)? == scope.identity_incarnation && status == payload_status,
        "retiring Audit observation identity mismatch"
    );
    match status {
        "active" => Ok(false),
        "deleting" => Ok(true),
        _ => anyhow::bail!("retired identity cannot append an Audit observation"),
    }
}

// Advisory de-duplication inspects at most the 64 most recent events of the
// queried scope; only those payloads are JSON-decoded.

/// Host-scope candidate read. The explicit `agent_id IS NULL` predicate lets the
/// planner order by host `event_seq` instead of scanning every agent's events.
pub(crate) const SCHEDULING_ADVISORY_HOST_CANDIDATES_SQL: &str = "\
SELECT json_extract(data_json, '$.created_at') FROM (
    SELECT kind, created_at, data_json FROM audit_events
    WHERE agent_id IS NULL
    ORDER BY event_seq DESC, created_at DESC LIMIT 64
) AS recent
WHERE kind = 'scheduling_advisory'
  AND json_type(data_json, '$.data.evidence') = 'array'
  AND EXISTS (
      SELECT 1 FROM json_each(recent.data_json, '$.data.evidence')
      WHERE type = 'text' AND value = ?1
  )";

/// Per-agent candidate read, kept separate from the host path so neither scope
/// is expressed through a nullable predicate branch.
pub(crate) const SCHEDULING_ADVISORY_AGENT_CANDIDATES_SQL: &str = "\
SELECT json_extract(data_json, '$.created_at') FROM (
    SELECT kind, created_at, data_json FROM audit_events
    WHERE agent_id = ?2
    ORDER BY event_seq DESC, created_at DESC LIMIT 64
) AS recent
WHERE kind = 'scheduling_advisory'
  AND json_type(data_json, '$.data.evidence') = 'array'
  AND EXISTS (
      SELECT 1 FROM json_each(recent.data_json, '$.data.evidence')
      WHERE type = 'text' AND value = ?1
  )";

impl AuditEventSink<'_> {
    /// Retirement observations do not admit commands or qualify event bodies.
    pub(crate) fn append_retiring_observation(
        &self,
        scope: &crate::runtime::resident_input_evidence::InputEvidenceScope,
        event: &AuditEvent,
    ) -> Result<Option<AuditEvent>> {
        // Active observations use the canonical writer, which checks identity
        // again in its own transaction. Only retirement needs this raw writer.
        if !self
            .db
            .read_for_preparation(|connection| retiring_audit_identity(connection, scope))?
        {
            return Ok(None);
        }
        self.db.transaction_with_context(
            RuntimeDbWriteContext::sync("audit_events.retiring_observation", "audit_events"),
            |tx| {
                anyhow::ensure!(
                    retiring_audit_identity(tx, scope)?,
                    "retiring Audit identity is no longer deleting"
                );
                append_audit_event_tx(tx, Some(&scope.agent_id), event)
                    .map(|(event, _)| Some(event))
            },
        )
    }

    pub fn append(&self, agent_id: Option<&str>, event: &AuditEvent) -> Result<AuditEvent> {
        self.db.transaction_with_context(
            RuntimeDbWriteContext::sync("audit_events.append", "audit_events"),
            |tx| append_audit_event_tx(tx, agent_id, event).map(|(event, _)| event),
        )
    }

    /// Check whether an audit event with the given id already exists.
    pub fn has_event_by_id(&self, event_id: &str) -> Result<bool> {
        self.db.with_read(|connection| {
            Ok(connection
                .query_row(
                    "SELECT 1 FROM audit_events WHERE audit_event_id = ?1",
                    [event_id],
                    |_| Ok(()),
                )
                .optional()?
                .is_some())
        })
    }

    pub fn append_many(
        &self,
        agent_id: Option<&str>,
        events: &[AuditEvent],
    ) -> Result<Vec<AuditEvent>> {
        self.db.transaction_with_context(
            RuntimeDbWriteContext::sync("audit_events.append_many", "audit_events"),
            |tx| {
                let mut appended = Vec::with_capacity(events.len());
                for event in events {
                    appended.push(append_audit_event_tx(tx, agent_id, event)?.0);
                }
                Ok(appended)
            },
        )
    }

    pub fn recent(&self, agent_id: Option<&str>, limit: usize) -> Result<Vec<AuditEvent>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        self.db.with_read(|connection| {
            let mut sql = String::from("SELECT data_json FROM audit_events");
            if agent_id.is_some() {
                sql.push_str(" WHERE agent_id = ?1");
            }
            sql.push_str(" ORDER BY event_seq DESC, created_at DESC LIMIT ?");
            let mut statement = connection.prepare(&sql)?;
            let mut events = if let Some(agent_id) = agent_id {
                audit_event_records(&mut statement, params![agent_id, limit])?
            } else {
                audit_event_records(&mut statement, params![limit])?
            };
            events.reverse();
            Ok(events)
        })
    }

    /// Rate-limit one advisory without decoding unrelated event payloads.
    ///
    /// Host and per-agent scopes use separate SQL so the host path can use the
    /// host `event_seq` ordering instead of scanning every agent's events (#4491).
    pub(crate) fn has_recent_scheduling_advisory(
        &self,
        agent_id: Option<&str>,
        evidence: &str,
        since: DateTime<Utc>,
    ) -> Result<bool> {
        self.db.with_read(|connection| {
            let mut statement = connection.prepare(match agent_id {
                Some(_) => SCHEDULING_ADVISORY_AGENT_CANDIDATES_SQL,
                None => SCHEDULING_ADVISORY_HOST_CANDIDATES_SQL,
            })?;
            let mut rows = match agent_id {
                Some(agent_id) => statement.query(params![evidence, agent_id])?,
                None => statement.query(params![evidence])?,
            };
            while let Some(row) = rows.next()? {
                if parse_timestamp(borrowed_sql_text(row, 0)?)? > since {
                    return Ok(true);
                }
            }
            Ok(false)
        })
    }

    pub fn latest_event_seq(&self, agent_id: Option<&str>) -> Result<Option<u64>> {
        self.db.with_read(|connection| {
            let value = if let Some(agent_id) = agent_id {
                connection.query_row(
                    "SELECT MAX(event_seq) FROM audit_events WHERE agent_id = ?1",
                    [agent_id],
                    |row| row.get::<_, Option<i64>>(0),
                )?
            } else {
                connection.query_row("SELECT MAX(event_seq) FROM audit_events", [], |row| {
                    row.get::<_, Option<i64>>(0)
                })?
            };
            value
                .map(|seq| u64::try_from(seq).context("stored audit event sequence is negative"))
                .transpose()
        })
    }

    pub fn max_event_seq(&self, agent_id: Option<&str>) -> Result<u64> {
        Ok(self.latest_event_seq(agent_id)?.unwrap_or(0))
    }

    pub fn range(
        &self,
        agent_id: Option<&str>,
        before_seq: Option<u64>,
        after_seq: Option<u64>,
        descending: bool,
        limit: usize,
    ) -> Result<Vec<AuditEvent>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let lower = i64::try_from(after_seq.unwrap_or(0))
            .context("audit event lower cursor exceeds SQLite integer range")?;
        let upper = before_seq
            .map(|seq| {
                i64::try_from(seq).context("audit event upper cursor exceeds SQLite integer range")
            })
            .transpose()?;
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        self.db.with_read(|connection| {
            let mut sql = String::from("SELECT data_json FROM audit_events WHERE event_seq > ?1");
            if upper.is_some() {
                sql.push_str(" AND event_seq < ?2");
            }
            if agent_id.is_some() {
                let param_index = if upper.is_some() { 3 } else { 2 };
                sql.push_str(&format!(" AND agent_id = ?{param_index}"));
            }
            if descending {
                sql.push_str(" ORDER BY event_seq DESC, created_at DESC");
            } else {
                sql.push_str(" ORDER BY event_seq ASC, created_at ASC");
            }
            let limit_param_index =
                2 + usize::from(upper.is_some()) + usize::from(agent_id.is_some());
            sql.push_str(&format!(" LIMIT ?{limit_param_index}"));
            let mut statement = connection.prepare(&sql)?;
            let mut params: Vec<Box<dyn rusqlite::ToSql>> = vec![Box::new(lower)];
            if let Some(upper) = upper {
                params.push(Box::new(upper));
            }
            if let Some(agent_id) = agent_id {
                params.push(Box::new(agent_id.to_owned()));
            }
            params.push(Box::new(limit));
            let events = statement
                .query_map(rusqlite::params_from_iter(params.iter()), |row| {
                    row.get::<_, String>(0)
                })?
                .map(|row| {
                    let payload = row?;
                    serde_json::from_str(&payload).map_err(Into::into)
                })
                .collect();
            events
        })
    }

    pub fn page_after(
        &self,
        agent_id: Option<&str>,
        after_event_seq: u64,
        limit: usize,
    ) -> Result<Vec<AuditEvent>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        self.db.with_read(|connection| {
            let mut sql = String::from("SELECT data_json FROM audit_events WHERE event_seq > ?1");
            if agent_id.is_some() {
                sql.push_str(" AND agent_id = ?2");
            }
            let limit_param_index = if agent_id.is_some() { 3 } else { 2 };
            sql.push_str(&format!(
                " ORDER BY event_seq ASC, created_at ASC LIMIT ?{limit_param_index}"
            ));
            let mut statement = connection.prepare(&sql)?;
            if let Some(agent_id) = agent_id {
                let after_event_seq = i64::try_from(after_event_seq)
                    .context("audit event cursor exceeds SQLite integer range")?;
                let rows = statement
                    .query_map(params![after_event_seq, agent_id, limit], |row| {
                        row.get::<_, String>(0)
                    })?;
                rows.map(|row| {
                    let payload = row?;
                    serde_json::from_str(&payload).map_err(Into::into)
                })
                .collect()
            } else {
                let after_event_seq = i64::try_from(after_event_seq)
                    .context("audit event cursor exceeds SQLite integer range")?;
                let rows = statement.query_map(params![after_event_seq, limit], |row| {
                    row.get::<_, String>(0)
                })?;
                rows.map(|row| {
                    let payload = row?;
                    serde_json::from_str(&payload).map_err(Into::into)
                })
                .collect()
            }
        })
    }
}

/// Only this repository's successful original SQL write can mint the source.
pub(in crate::runtime_db) struct OriginalDelegationWrite<'tx, 'connection> {
    tx: &'tx Transaction<'connection>,
    delegation_id: &'tx str,
}
impl OriginalDelegationWrite<'_, '_> {
    pub(in crate::runtime_db) fn source_in<'a>(&'a self, tx: &Transaction<'_>) -> Result<&'a str> {
        anyhow::ensure!(
            std::ptr::eq(self.tx, tx),
            "Delegation source crossed transaction"
        );
        Ok(self.delegation_id)
    }
}

pub(in crate::runtime_db) fn upsert_work_item_delegation_tx(
    tx: &Transaction<'_>,
    record: &WorkItemDelegationRecord,
) -> Result<()> {
    upsert_work_item_delegation_with_ack_tx(tx, record).map(|_| ())
}

pub(in crate::runtime_db) fn upsert_work_item_delegation_with_ack_tx(
    tx: &Transaction<'_>,
    record: &WorkItemDelegationRecord,
) -> Result<bool> {
    let payload_json = serde_json::to_string(record)?;
    let state = enum_string(&record.state)?;
    let changed = tx.execute(
        "INSERT INTO work_item_delegations (
            delegation_id, parent_agent_id, parent_work_item_id, child_agent_id,
            child_work_item_id, state, created_at, updated_at, payload_json
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
         ON CONFLICT(delegation_id) DO UPDATE SET
            parent_agent_id = excluded.parent_agent_id,
            parent_work_item_id = excluded.parent_work_item_id,
            child_agent_id = excluded.child_agent_id,
            child_work_item_id = excluded.child_work_item_id,
            state = excluded.state,
            created_at = excluded.created_at,
            updated_at = excluded.updated_at,
            payload_json = excluded.payload_json
         WHERE excluded.updated_at >= work_item_delegations.updated_at",
        params![
            record.delegation_id,
            record.parent_agent_id,
            record.parent_work_item_id,
            record.child_agent_id,
            record.child_work_item_id,
            state,
            timestamp(record.created_at),
            timestamp(record.updated_at),
            payload_json,
        ],
    )?;
    if changed == 1 {
        // Older schema fixtures and the upgrade collector precede Task schema.
        // They receive their fixed inventory at the migration cut instead.
        let installed: bool = tx.query_row(
            "SELECT COALESCE(MAX(version),0)>=?1 FROM schema_migrations",
            [super::task_snapshot::TASK_DOMAIN_VERSION],
            |row| row.get(0),
        )?;
        if installed {
            let observed = OriginalDelegationWrite {
                tx,
                delegation_id: &record.delegation_id,
            };
            super::task_snapshot::register_delegation_write_tx(tx, &observed)?;
        }
    }
    Ok(changed == 1)
}

pub(crate) fn upsert_work_item_continuation_tx(
    tx: &Transaction<'_>,
    record: &WorkItemContinuationFrame,
) -> Result<bool> {
    let payload_json = serde_json::to_string(record)?;
    let existing = tx
        .query_row(
            "SELECT payload_json FROM work_item_continuations WHERE continuation_id = ?1",
            [&record.id],
            |row| row.get::<_, String>(0),
        )
        .optional()?;
    if existing.as_deref() == Some(payload_json.as_str()) {
        return Ok(false);
    }
    let return_policy = enum_string(&record.return_policy)?;
    let state = enum_string(&record.state)?;
    let changed = tx.execute(
        "INSERT INTO work_item_continuations (
            continuation_id, agent_id, suspended_work_item_id, active_work_item_id,
            return_policy, state, created_at, updated_at, resolved_at, cancelled_at,
            resolution_reason, last_turn_id, payload_json
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
         ON CONFLICT(continuation_id) DO UPDATE SET
            agent_id = excluded.agent_id,
            suspended_work_item_id = excluded.suspended_work_item_id,
            active_work_item_id = excluded.active_work_item_id,
            return_policy = excluded.return_policy,
            state = excluded.state,
            created_at = excluded.created_at,
            updated_at = excluded.updated_at,
            resolved_at = excluded.resolved_at,
            cancelled_at = excluded.cancelled_at,
            resolution_reason = excluded.resolution_reason,
            last_turn_id = excluded.last_turn_id,
            payload_json = excluded.payload_json
         WHERE excluded.updated_at >= work_item_continuations.updated_at",
        params![
            record.id,
            record.agent_id,
            record.suspended_work_item_id,
            record.active_work_item_id,
            return_policy,
            state,
            timestamp(record.created_at),
            timestamp(record.updated_at),
            record.resolved_at.map(timestamp),
            record.cancelled_at.map(timestamp),
            record.resolution_reason.as_deref(),
            record.turn_id.as_deref(),
            payload_json,
        ],
    )?;
    Ok(changed != 0)
}

fn upsert_context_episode_tx(tx: &Transaction<'_>, record: &ContextEpisodeRecord) -> Result<()> {
    if super::episode_snapshot::validate_immutable_episode_upsert_tx(tx, record)? {
        return Ok(());
    }
    let payload_json = serde_json::to_string(record)?;
    let boundary_reason = enum_string(&record.boundary_reason)?;
    tx.execute(
        "INSERT INTO context_episode_anchors (
            episode_id, agent_id, workspace_id, work_item_id, boundary_reason,
            start_turn_index, end_turn_index, started_at, ended_at, payload_json
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
         ON CONFLICT(episode_id) DO UPDATE SET
            agent_id = excluded.agent_id,
            workspace_id = excluded.workspace_id,
            work_item_id = excluded.work_item_id,
            boundary_reason = excluded.boundary_reason,
            start_turn_index = excluded.start_turn_index,
            end_turn_index = excluded.end_turn_index,
            started_at = excluded.started_at,
            ended_at = excluded.ended_at,
            payload_json = excluded.payload_json
         WHERE excluded.ended_at >= context_episode_anchors.ended_at",
        params![
            record.id,
            record.agent_id,
            record.workspace_id,
            record.current_work_item_id,
            boundary_reason,
            record.start_turn_index as i64,
            record.end_turn_index as i64,
            timestamp(record.created_at),
            timestamp(record.finalized_at),
            payload_json,
        ],
    )?;
    Ok(())
}

pub(crate) fn upsert_external_trigger_tx(
    tx: &Transaction<'_>,
    record: &ExternalTriggerRecord,
) -> Result<()> {
    upsert_external_trigger_with_write_tx(tx, record).map(|_| ())
}

pub(crate) fn upsert_external_trigger_with_write_tx(
    tx: &Transaction<'_>,
    record: &ExternalTriggerRecord,
) -> Result<bool> {
    if record.status == ExternalTriggerStatus::Active {
        super::reclamation::ensure_work_admission_tx(tx, &record.target_agent_id)?;
    }
    let payload_json = serde_json::to_string(record)?;
    let status = match record.status {
        ExternalTriggerStatus::Active => "active",
        ExternalTriggerStatus::Revoked => "revoked",
    };
    let revoked_at = record
        .revoked_at
        .map(external_trigger_timestamp)
        .transpose()?;
    let last_delivered_at = record
        .last_delivered_at
        .map(external_trigger_timestamp)
        .transpose()?;
    let created_at = external_trigger_timestamp(record.created_at)?;
    let changed = tx.execute(
        "INSERT INTO external_triggers (
            external_trigger_id, target_agent_id, trigger_url,
            token_hash, status, created_at, revoked_at, last_delivered_at,
           delivery_count, payload_json
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
         ON CONFLICT(external_trigger_id) DO UPDATE SET
            target_agent_id = excluded.target_agent_id,
            trigger_url = excluded.trigger_url,
            token_hash = excluded.token_hash,
            status = excluded.status,
            created_at = excluded.created_at,
            revoked_at = excluded.revoked_at,
            last_delivered_at = excluded.last_delivered_at,
            delivery_count = excluded.delivery_count,
            payload_json = excluded.payload_json
         WHERE excluded.delivery_count > external_triggers.delivery_count
            OR (
                excluded.delivery_count = external_triggers.delivery_count
                AND COALESCE(excluded.last_delivered_at, '') > COALESCE(external_triggers.last_delivered_at, '')
            )
            OR (
                excluded.delivery_count = external_triggers.delivery_count
                AND COALESCE(excluded.last_delivered_at, '') = COALESCE(external_triggers.last_delivered_at, '')
                AND COALESCE(excluded.revoked_at, '') > COALESCE(external_triggers.revoked_at, '')
            )
            OR (
                excluded.delivery_count = external_triggers.delivery_count
                AND COALESCE(excluded.last_delivered_at, '') = COALESCE(external_triggers.last_delivered_at, '')
                AND COALESCE(excluded.revoked_at, '') = COALESCE(external_triggers.revoked_at, '')
                AND excluded.created_at >= external_triggers.created_at
            )",
        params![
            record.external_trigger_id,
            record.target_agent_id,
           record.token,
            record.token_hash,
            status,
            created_at,
            revoked_at,
            last_delivered_at,
            record.delivery_count as i64,
            payload_json,
        ],
    )?;
    Ok(changed == 1)
}

/// Actual affected IDs from the original ensure/reset SQL exits.
pub(crate) fn ensure_default_external_trigger_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    delivery_mode: CallbackDeliveryMode,
    now: DateTime<Utc>,
    external_trigger_id: &str,
    token: &str,
    actual_ids: &mut BTreeSet<String>,
) -> Result<(ExternalTriggerRecord, Option<ExternalTriggerRecord>, bool)> {
    if let Some(descriptor) = active_default_for_agent_tx(tx, agent_id)? {
        if descriptor.token.is_some() {
            return Ok((descriptor, None, false));
        }

        let mut revoked = descriptor;
        revoked.status = ExternalTriggerStatus::Revoked;
        revoked.revoked_at = Some(now);
        if upsert_external_trigger_with_write_tx(tx, &revoked)? {
            actual_ids.insert(clone_external_trigger_text(&revoked.external_trigger_id)?);
        }

        let descriptor = default_external_trigger_record(
            agent_id,
            delivery_mode,
            now,
            external_trigger_id,
            token,
        )?;
        if upsert_external_trigger_with_write_tx(tx, &descriptor)? {
            actual_ids.insert(clone_external_trigger_text(
                &descriptor.external_trigger_id,
            )?);
        }
        return Ok((descriptor, Some(revoked), true));
    }

    let descriptor =
        default_external_trigger_record(agent_id, delivery_mode, now, external_trigger_id, token)?;
    if upsert_external_trigger_with_write_tx(tx, &descriptor)? {
        actual_ids.insert(clone_external_trigger_text(
            &descriptor.external_trigger_id,
        )?);
    }
    Ok((descriptor, None, true))
}
pub(crate) fn reset_default_external_trigger_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    delivery_mode: CallbackDeliveryMode,
    now: DateTime<Utc>,
    external_trigger_id: &str,
    token: &str,
    actual_ids: &mut BTreeSet<String>,
) -> Result<(ExternalTriggerRecord, Option<ExternalTriggerRecord>)> {
    let revoked = if let Some(descriptor) = active_default_for_agent_tx(tx, agent_id)? {
        let mut revoked = descriptor;
        revoked.status = ExternalTriggerStatus::Revoked;
        revoked.revoked_at = Some(now);
        if upsert_external_trigger_with_write_tx(tx, &revoked)? {
            actual_ids.insert(clone_external_trigger_text(&revoked.external_trigger_id)?);
        }
        Some(revoked)
    } else {
        None
    };

    let descriptor =
        default_external_trigger_record(agent_id, delivery_mode, now, external_trigger_id, token)?;
    if upsert_external_trigger_with_write_tx(tx, &descriptor)? {
        actual_ids.insert(clone_external_trigger_text(
            &descriptor.external_trigger_id,
        )?);
    }
    Ok((descriptor, revoked))
}
fn active_default_for_agent_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
) -> Result<Option<ExternalTriggerRecord>> {
    external_trigger_on(
        tx,
        "SELECT payload_json
         FROM external_triggers
         WHERE target_agent_id = ?1 AND status = 'active'
         ORDER BY created_at DESC, external_trigger_id ASC
         LIMIT 1",
        [agent_id],
    )
}

fn external_trigger_timestamp(value: DateTime<Utc>) -> Result<String> {
    Ok(timestamp(value))
}

fn clone_external_trigger_text(text: &str) -> Result<String> {
    Ok(text.to_owned())
}

fn default_external_trigger_record(
    agent_id: &str,
    delivery_mode: CallbackDeliveryMode,
    now: DateTime<Utc>,
    external_trigger_id: &str,
    token: &str,
) -> Result<ExternalTriggerRecord> {
    let external_trigger_id = clone_external_trigger_text(external_trigger_id)?;
    let target_agent_id = clone_external_trigger_text(agent_id)?;
    let token = clone_external_trigger_text(token)?;
    let token_hash = crate::callbacks::hash_callback_token(&token);
    Ok(ExternalTriggerRecord {
        external_trigger_id,
        target_agent_id,
        scope: ExternalTriggerScope::Agent,
        delivery_mode,
        token: Some(token),
        token_hash,
        status: ExternalTriggerStatus::Active,
        created_at: now,
        revoked_at: None,
        last_delivered_at: None,
        delivery_count: 0,
    })
}

fn insert_operator_notification_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    record: &OperatorNotificationRecord,
) -> Result<()> {
    let payload_json = serde_json::to_string(record)?;
    tx.execute(
        "INSERT OR IGNORE INTO operator_notifications (
            notification_id, agent_id, created_at, payload_json
         )
         SELECT ?1, ?2, ?3, ?4
         WHERE NOT EXISTS (
             SELECT 1 FROM agent_identities
             WHERE agent_id = ?2 AND status IN ('deleted', 'archived')
         )",
        params![
            record.notification_id,
            agent_id,
            timestamp(record.created_at),
            payload_json,
        ],
    )?;
    Ok(())
}

fn upsert_operator_transport_binding_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    record: &OperatorTransportBinding,
) -> Result<()> {
    let payload_json = serde_json::to_string(record)?;
    let status = enum_string(&record.status)?;
    tx.execute(
        "INSERT INTO operator_transport_bindings (
            binding_id, target_agent_id, status, created_at, payload_json
         ) VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(binding_id) DO UPDATE SET
            target_agent_id = excluded.target_agent_id,
            status = excluded.status,
            created_at = excluded.created_at,
            payload_json = excluded.payload_json",
        params![
            record.binding_id,
            agent_id,
            status,
            timestamp(record.created_at),
            payload_json,
        ],
    )?;
    Ok(())
}

fn upsert_operator_delivery_record_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    record: &OperatorDeliveryRecord,
) -> Result<()> {
    let payload_json = serde_json::to_string(record)?;
    tx.execute(
        "INSERT INTO operator_delivery_records (
            delivery_intent_id, agent_id, created_at, payload_json
         ) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(delivery_intent_id) DO UPDATE SET
            agent_id = excluded.agent_id,
            created_at = excluded.created_at,
            payload_json = excluded.payload_json",
        params![
            record.delivery_intent_id,
            agent_id,
            timestamp(record.created_at),
            payload_json,
        ],
    )?;
    Ok(())
}

#[derive(Debug, thiserror::Error)]
#[error("task target was deleted before terminal publication")]
pub(crate) struct TaskTargetDeleted;

pub(crate) fn original_task_deletion_fenced_on(
    connection: &Connection,
    agent_id: &str,
    task_id: &str,
) -> Result<bool> {
    let raw: Option<String> = connection
        .query_row(
            "SELECT payload_json FROM tasks WHERE task_id=?1 AND owner_agent_id=?2",
            params![task_id, agent_id],
            |row| row.get(0),
        )
        .optional()?;
    let Some(raw) = raw else {
        return Ok(false);
    };
    let task = decode_task_payload(&raw)?;
    anyhow::ensure!(
        task.id == task_id && task.agent_id == agent_id,
        "worktree deletion Task projection mismatch"
    );
    if task.detail.as_ref().is_some_and(|detail| {
        detail["worktree"]["cleanup_reason"].as_str() == Some("agent_deleted")
    }) {
        return Ok(true);
    }
    let Some(target) = task.target() else {
        return Ok(false);
    };
    task_target_is_deleted(connection, &target)
}

/// Historical target identity is resolved by generation, never rebound by name.
pub(crate) fn task_target_is_deleted(
    connection: &rusqlite::Connection,
    target: &crate::types::TaskTargetRef,
) -> Result<bool> {
    let payload: Option<String> = connection
        .query_row(
            "SELECT payload_json FROM agent_identities WHERE agent_id = ?1",
            [&target.agent_id],
            |row| row.get(0),
        )
        .optional()?;
    let Some(payload) = payload else {
        return Ok(false);
    };
    let identity = decode_agent_identity_payload(&payload)?;
    let expected = match target.incarnation {
        Some(0) => return Ok(false),
        Some(value) => value,
        None if identity.incarnation == 1 => 1,
        None => return Ok(false),
    };
    Ok(identity.incarnation > expected
        || (identity.incarnation == expected
            && matches!(
                identity.status,
                AgentRegistryStatus::Deleting | AgentRegistryStatus::Deleted
            )))
}

pub(crate) fn upsert_interrupted_child_task_stop_tx(
    tx: &Transaction<'_>,
    proof: &super::task_stop::TaskStopWriteProof<'_, '_>,
    record: &TaskRecord,
) -> Result<bool> {
    anyhow::ensure!(
        proof.interrupted_child_cancellation(tx, record)?,
        "TaskStop does not authorize interrupted child cancellation"
    );
    write_task_row_tx(tx, record)
}

pub(in crate::runtime_db) fn update_original_child_monitor_binding_tx(
    tx: &Transaction<'_>,
    proof: &super::transitions::ExistingOriginalChildBindingWriteProof<'_, '_, '_>,
    record: &TaskRecord,
) -> Result<bool> {
    proof.validate_transaction(tx)?;
    let existing = tx
        .query_row(
            "SELECT payload_json FROM tasks WHERE task_id=?1",
            [&record.id],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .map(|raw| decode_task_payload(&raw))
        .transpose()?
        .context("existing child binding Task disappeared")?;
    proof.validate_existing(tx, &existing, record)?;
    if matches!(
        task_transition(&existing, record)?,
        StateTransitionOutcome::Idempotent
    ) {
        return Ok(false);
    }
    write_task_row_with_mode_tx(tx, record, TaskRowWriteMode::ExistingOriginalBinding)
}
pub(in crate::runtime_db) fn update_original_child_running_tx(
    tx: &Transaction<'_>,
    proof: &super::transitions::ExistingOriginalChildRunningWriteProof<'_, '_, '_>,
    record: &TaskRecord,
) -> Result<bool> {
    proof.validate_transaction(tx)?;
    let raw: String = tx
        .query_row(
            "SELECT payload_json FROM tasks WHERE task_id=?1",
            [&record.id],
            |row| row.get(0),
        )
        .context("existing Running Task disappeared")?;
    let existing = decode_task_payload(&raw)?;
    proof.validate_existing(tx, &existing, record)?;
    if task_transition(&existing, record)? == StateTransitionOutcome::Idempotent {
        return Ok(false);
    }
    write_task_row_with_mode_tx(tx, record, TaskRowWriteMode::ExistingOriginalRunning)
}

/// The primary row's outcome and every row actually changed by this write.
/// The owner validates this finite set before publishing final transaction facts.
#[derive(Debug, Clone, Default)]
pub(crate) struct WaitConditionWrites {
    pub primary_applied: bool,
    pub wait_ids: BTreeSet<String>,
    pub turn_ids: BTreeSet<String>,
}
impl WaitConditionWrites {
    fn insert_id(ids: &mut BTreeSet<String>, id: &str) -> Result<()> {
        if !ids.contains(id) {
            ids.insert(id.to_owned());
        }
        Ok(())
    }

    pub(crate) fn extend(&mut self, other: Self) -> Result<()> {
        let nodes = other.wait_ids.difference(&self.wait_ids).count()
            + other.turn_ids.difference(&self.turn_ids).count();
        if nodes > 0 {
            // Strings move; only new destination slots allocate. Admit both
            // sets before changing either set or the primary outcome.
        }
        self.primary_applied |= other.primary_applied;
        for id in other.wait_ids {
            if !self.wait_ids.contains(&id) {
                self.wait_ids.insert(id);
            }
        }
        for id in other.turn_ids {
            if !self.turn_ids.contains(&id) {
                self.turn_ids.insert(id);
            }
        }
        Ok(())
    }
}

pub(crate) fn upsert_wait_condition_tx(
    tx: &Transaction<'_>,
    record: &WaitConditionRecord,
) -> Result<bool> {
    Ok(upsert_wait_condition_with_writes_tx(tx, record)?.primary_applied)
}

pub(crate) fn upsert_wait_condition_with_writes_tx(
    tx: &Transaction<'_>,
    record: &WaitConditionRecord,
) -> Result<WaitConditionWrites> {
    if matches!(
        record.status,
        WaitConditionStatus::Active | WaitConditionStatus::Triggered
    ) {
        super::reclamation::ensure_work_admission_tx(tx, &record.agent_id)?;
    }
    let mut statement =
        tx.prepare("SELECT payload_json FROM wait_conditions WHERE wait_condition_id = ?1")?;
    let existing = statement
        .query([&record.id])?
        .next()?
        .map(|row| {
            let payload = row.get_ref(0)?.as_str()?;
            decode_wait_condition_payload(payload)
        })
        .transpose()?;
    if let Some(existing) = existing.as_ref() {
        match wait_condition_transition(existing, record)? {
            StateTransitionOutcome::Applied => {}
            StateTransitionOutcome::Idempotent => return Ok(WaitConditionWrites::default()),
        }
    }
    let mut writes = WaitConditionWrites::default();
    if matches!(
        record.status,
        crate::types::WaitConditionStatus::Active | crate::types::WaitConditionStatus::Triggered
    ) {
        writes.extend(cancel_stale_unresolved_wait_owner_rows_tx(tx, record)?)?;
    }

    let payload_json = serde_json::to_string(record)?;
    let status = match record.status {
        WaitConditionStatus::Active => "active",
        WaitConditionStatus::Triggered => "triggered",
        WaitConditionStatus::Resolved => "resolved",
        WaitConditionStatus::Cancelled => "cancelled",
        WaitConditionStatus::Expired => "expired",
    };
    let kind = match record.kind {
        crate::types::WaitConditionKind::Task => "task",
        crate::types::WaitConditionKind::External => "external",
        crate::types::WaitConditionKind::Operator => "operator",
        crate::types::WaitConditionKind::Timer => "timer",
        crate::types::WaitConditionKind::System => "system",
    };
    let wake_sources_json = serde_json::to_string(&record.wake_sources)?;
    let continuation_json = record
        .continuation
        .as_ref()
        .map(|value| serde_json::to_string(value).map_err(anyhow::Error::from))
        .transpose()?;
    let created_at = wait_sql_timestamp(record.created_at)?;
    let updated_at = wait_sql_timestamp(record.updated_at)?;
    let expires_at = record.expires_at.map(wait_sql_timestamp).transpose()?;
    let resolved_at = record.resolved_at.map(wait_sql_timestamp).transpose()?;
    let cancelled_at = record.cancelled_at.map(wait_sql_timestamp).transpose()?;
    let triggered_at = record.triggered_at().map(wait_sql_timestamp).transpose()?;
    let changed = holon_storage::wait::upsert_wait_row_tx(
        tx,
        record,
        status,
        kind,
        holon_storage::wait::WaitRow {
            created_at: &created_at,
            updated_at: &updated_at,
            expires_at: expires_at.as_deref(),
            resolved_at: resolved_at.as_deref(),
            cancelled_at: cancelled_at.as_deref(),
            triggered_at: triggered_at.as_deref(),
            wake_sources_json: &wake_sources_json,
            continuation_json: continuation_json.as_deref(),
            payload_json: &payload_json,
        },
    )?;
    if changed == 1 {
        writes.primary_applied = true;
        WaitConditionWrites::insert_id(&mut writes.wait_ids, &record.id)?;
        if let Some(turn_id) = record.turn_id.as_deref() {
            WaitConditionWrites::insert_id(&mut writes.turn_ids, turn_id)?;
        }
        let _ = bump_source_revision_tx(
            tx,
            SOURCE_WAIT,
            &record.id,
            &record.agent_id,
            record.turn_id.as_deref(),
            record.updated_at,
        )?;
        if let Some(turn_id) = record.turn_id.as_deref() {
            let _ = bump_turn_revision_tx(
                tx,
                &record.agent_id,
                turn_id,
                true,
                true,
                record.updated_at,
            )?;
        }
    }
    Ok(writes)
}

fn wait_sql_timestamp(value: DateTime<Utc>) -> Result<String> {
    Ok(timestamp(value))
}

/// Cancel stale unresolved wait rows that own the same key as an incoming
/// active/triggered registration: (agent_id, work_item_id), or (agent_id) when
/// work_item_id is NULL. Migration 44 enforces at most one unresolved row per
/// owner via partial unique indexes; a trigger settlement racing a
/// re-registration can leave an older unresolved row behind, and writing the
/// next registration would violate the index and roll back the whole
/// transition — which the runtime classifies as a fatal loop failure. Newest
/// registration wins, matching converge_unresolved_wait_owners.
fn cancel_stale_unresolved_wait_owner_rows_tx(
    tx: &Transaction<'_>,
    record: &WaitConditionRecord,
) -> Result<WaitConditionWrites> {
    // Freeze every candidate before updating the table being scanned.
    let rows = {
        let mut statement = holon_storage::wait::prepare_unresolved_replacements(tx)?;
        let mut cursor =
            statement.query(params![record.agent_id, record.work_item_id, record.id])?;
        let mut rows = Vec::new();
        while let Some(row) = cursor.next()? {
            let wait_id = row.get_ref(0)?.as_str()?;
            let payload = row.get_ref(1)?.as_str()?;
            let stale = decode_wait_condition_payload(payload)?;
            rows.push((wait_id.to_owned(), stale));
        }
        rows
    };
    let mut cancelled = Vec::new();
    let mut writes = WaitConditionWrites::default();
    for (wait_id, mut stale) in rows {
        if stale.updated_at > record.updated_at {
            // A newer unresolved wait already owns this key; surface the
            // stale write as a conflict instead of discarding the live wait.
            continue;
        }
        stale.status = crate::types::WaitConditionStatus::Cancelled;
        stale.updated_at = record.updated_at;
        stale.resolved_at = None;
        stale.cancelled_at = Some(record.updated_at);
        let payload_json = serde_json::to_string(&stale)?;
        let updated_at = wait_sql_timestamp(record.updated_at)?;
        let changed =
            holon_storage::wait::cancel_wait_row_tx(tx, &wait_id, &updated_at, &payload_json)?;
        if changed > 0 {
            WaitConditionWrites::insert_id(&mut writes.wait_ids, &stale.id)?;
        }
        if let Some(turn_id) = stale.turn_id.as_deref() {
            WaitConditionWrites::insert_id(&mut writes.turn_ids, turn_id)?;
        }
        // Mirror the revision bookkeeping applied to every other wait
        // mutation: conversation consumers invalidate cached wait state via
        // source/turn revisions, so a cancelled row must not keep its
        // pre-cancellation revisions.
        let _ = bump_source_revision_tx(
            tx,
            SOURCE_WAIT,
            &stale.id,
            &stale.agent_id,
            stale.turn_id.as_deref(),
            stale.updated_at,
        )?;
        if let Some(turn_id) = stale.turn_id.as_deref() {
            let _ =
                bump_turn_revision_tx(tx, &stale.agent_id, turn_id, true, true, stale.updated_at)?;
        }
        cancelled.push(wait_id);
    }
    if !cancelled.is_empty() {
        tracing::warn!(
            agent_id = %record.agent_id,
            work_item_id = ?record.work_item_id,
            replacement_wait_condition_id = %record.id,
            cancelled_wait_condition_ids = ?cancelled,
            "cancelled stale unresolved wait conditions superseded by newer registration"
        );
    }
    Ok(writes)
}

fn timer_message_has_unsettled_consumption_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    message_id: &str,
) -> Result<bool> {
    // A triggered wait alone is not consumption. Its admitted attempt/turn is
    // the responsibility fence; dropping an unadmitted tick must not resolve
    // the wait or remove its independent business blocker.
    tx.query_row(
        "SELECT
           EXISTS(SELECT 1 FROM provider_queue_parking
             WHERE agent_id = ?1 AND message_id = ?2)
           OR EXISTS(
             SELECT 1 FROM execution_protocol_attempts a
             WHERE a.agent_id = ?1
               AND a.lifecycle_state IN ('open', 'interrupted', 'protocol_violation')
               AND (json_extract(a.payload_json, '$.source_message_id') = ?2
                 OR json_extract(a.source_identity_json, '$.message_id') = ?2
                 OR json_extract(a.source_identity_json, '$.trigger_message_id') = ?2
                 OR EXISTS(
                   SELECT 1 FROM wait_conditions w
                   WHERE w.agent_id = a.agent_id AND w.trigger_message_id = ?2
                     AND w.wait_condition_id =
                       json_extract(a.source_identity_json, '$.wait_id'))))
           OR EXISTS(
             SELECT 1 FROM turn_records t
             WHERE t.agent_id = ?1
               AND (t.terminal_kind IS NULL OR t.terminal_kind = 'interrupted')
               AND (t.trigger_message_id = ?2
                 OR EXISTS(SELECT 1 FROM json_each(t.payload_json, '$.input_message_ids')
                   WHERE value = ?2)
                 OR EXISTS(SELECT 1 FROM json_each(t.payload_json, '$.idle_input_batch.items')
                   WHERE json_extract(value, '$.message_id') = ?2)
                 OR EXISTS(
                   SELECT 1 FROM json_each(t.payload_json, '$.live_input_batches') b,
                     json_each(b.value, '$.items') i
                   WHERE json_extract(i.value, '$.message_id') = ?2)))",
        params![agent_id, message_id],
        |row| row.get(0),
    )
    .map_err(Into::into)
}

pub(crate) fn timer_terminal_retirement_event_id(message: &str) -> Result<String> {
    Ok(format!("audit:timer-wake-terminal-retired:{message}"))
}

pub(crate) fn retire_terminal_timer_wake_tx(
    tx: &Transaction<'_>,
    entry: &QueueEntryRecord,
    retired_at: DateTime<Utc>,
) -> Result<bool> {
    retire_terminal_timer_wake_with_audits_tx(tx, entry, retired_at, &mut Vec::new())
}

pub(crate) fn retire_terminal_timer_wake_with_audits_tx(
    tx: &Transaction<'_>,
    entry: &QueueEntryRecord,
    retired_at: DateTime<Utc>,
    actual_audits: &mut Vec<AuditEvent>,
) -> Result<bool> {
    if !is_terminal_queue_entry_status(&entry.status) {
        return Ok(false);
    }
    let wake = tx
        .query_row(
            "SELECT w.timer_id, w.fire_count, m.payload_json
             FROM timer_wakes w
             JOIN timers t ON t.timer_id = w.timer_id
             JOIN messages m ON m.message_id = w.message_id
             JOIN queue_entries q ON q.message_id = w.message_id
             WHERE w.message_id = ?1 AND w.status = 'pending'
               AND t.agent_id = ?2 AND m.agent_id = ?2 AND q.agent_id = ?2
               AND q.payload_json = ?3 AND q.status = ?4",
            params![
                entry.message_id,
                entry.agent_id,
                serde_json::to_string(entry)?,
                enum_string(&entry.status)?
            ],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, String>(2)?,
                ))
            },
        )
        .optional()?;
    let Some((timer_id, fire_count, message_payload)) = wake else {
        return Ok(false);
    };
    let message = decode_message_payload(&message_payload)?;
    if message.id != entry.message_id
        || message.agent_id != entry.agent_id
        || !matches!(&message.origin, MessageOrigin::Timer { timer_id: id } if id == &timer_id)
        || message
            .metadata
            .as_ref()
            .and_then(|metadata| metadata.get("timer_fire_count"))
            .is_some_and(|count| count.as_u64() != Some(fire_count as u64))
        || timer_message_has_unsettled_consumption_tx(tx, &entry.agent_id, &entry.message_id)?
    {
        return Ok(false);
    }
    let changed = tx.execute(
        "UPDATE timer_wakes
         SET status = 'cancelled', updated_at = MAX(updated_at, ?4), cancelled_at = ?4
         WHERE timer_id = ?1 AND message_id = ?2 AND fire_count = ?3 AND status = 'pending'",
        params![
            timer_id,
            entry.message_id,
            fire_count,
            timestamp(retired_at.max(entry.updated_at))
        ],
    )?;
    if changed == 1 {
        let mut event = AuditEvent::legacy(
            "timer_wake_terminal_retired",
            serde_json::json!({
                "timer_id": timer_id, "message_id": entry.message_id, "fire_count": fire_count,
                "queue_status": entry.status, "reason": "terminal_source_without_unsettled_consumption",
            }),
        );
        event.id = timer_terminal_retirement_event_id(&entry.message_id)?;
        event.created_at = retired_at.max(entry.updated_at);
        let (actual, inserted) =
            super::evidence::append_audit_event_tx(tx, Some(&entry.agent_id), &event)?;
        if inserted {
            reserve_source_vec_slot(actual_audits)?;
            actual_audits.push(actual);
        }
    }
    Ok(changed == 1)
}

pub(crate) fn upsert_queue_entry_tx(
    tx: &Transaction<'_>,
    record: &QueueEntryRecord,
) -> Result<bool> {
    upsert_queue_entry_with_audits_tx(tx, record, &mut Vec::new())
}

pub(crate) fn upsert_queue_entry_with_audits_tx(
    tx: &Transaction<'_>,
    record: &QueueEntryRecord,
    actual_audits: &mut Vec<AuditEvent>,
) -> Result<bool> {
    if matches!(
        record.status,
        QueueEntryStatus::Queued | QueueEntryStatus::Dequeued | QueueEntryStatus::Interrupted
    ) {
        super::reclamation::ensure_work_admission_tx(tx, &record.agent_id)?;
    }
    let existing = tx
        .query_row(
            "SELECT payload_json FROM queue_entries WHERE message_id = ?1",
            [&record.message_id],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .map(|payload| decode_queue_entry_payload(&payload))
        .transpose()?;
    if let Some(existing) = existing.as_ref() {
        match queue_entry_transition(existing, record)? {
            StateTransitionOutcome::Applied => {}
            StateTransitionOutcome::Idempotent => return Ok(false),
        }
    }

    let payload_json = serde_json::to_string(record)?;
    let priority = enum_string(&record.priority)?;
    let status = enum_string(&record.status)?;
    let changed = tx.execute(
        "INSERT INTO queue_entries (
            message_id, agent_id, priority, status, created_at, updated_at, payload_json
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
         ON CONFLICT(message_id) DO UPDATE SET
            agent_id = excluded.agent_id,
            priority = excluded.priority,
            status = excluded.status,
            created_at = excluded.created_at,
            updated_at = excluded.updated_at,
            payload_json = excluded.payload_json
         WHERE excluded.updated_at >= queue_entries.updated_at",
        params![
            record.message_id,
            record.agent_id,
            priority,
            status,
            timestamp(record.created_at),
            timestamp(record.updated_at),
            payload_json,
        ],
    )?;
    if changed == 1 {
        retire_terminal_timer_wake_with_audits_tx(tx, record, record.updated_at, actual_audits)?;
        let assigned_turn_id = assigned_turn_id_tx(tx, &record.agent_id, &record.message_id)?;
        let _ = bump_source_revision_tx(
            tx,
            SOURCE_OPERATOR,
            &record.message_id,
            &record.agent_id,
            assigned_turn_id.as_deref(),
            record.updated_at,
        )?;
        if let Some(turn_id) = assigned_turn_id.as_deref() {
            let _ = bump_turn_revision_tx(
                tx,
                &record.agent_id,
                turn_id,
                true,
                true,
                record.updated_at,
            )?;
        }
    }
    Ok(changed == 1)
}

pub(crate) fn compare_and_set_queue_entry_tx(
    tx: &Transaction<'_>,
    expected: &QueueEntryRecord,
    record: &QueueEntryRecord,
) -> Result<bool> {
    compare_and_set_queue_entry_with_audits_tx(tx, expected, record, &mut Vec::new())
}

#[derive(Debug, thiserror::Error)]
#[error("queue compare-and-set SQL failed")]
pub(super) struct QueueCompareAndSetSqlFailure;

pub(crate) fn compare_and_set_queue_entry_with_audits_tx(
    tx: &Transaction<'_>,
    expected: &QueueEntryRecord,
    record: &QueueEntryRecord,
    actual_audits: &mut Vec<AuditEvent>,
) -> Result<bool> {
    if expected.message_id != record.message_id || expected.agent_id != record.agent_id {
        return Err(anyhow!(
            "queue compare-and-set identity must remain unchanged"
        ));
    }
    queue_entry_transition(expected, record)?;
    if matches!(
        record.status,
        QueueEntryStatus::Queued | QueueEntryStatus::Dequeued | QueueEntryStatus::Interrupted
    ) {
        super::reclamation::ensure_work_admission_tx(tx, &record.agent_id)?;
    }

    let expected_payload_json = serde_json::to_string(expected)?;
    let payload_json = serde_json::to_string(record)?;
    let priority = enum_string(&record.priority)?;
    let status = enum_string(&record.status)?;
    let changed = tx
        .execute(
            "UPDATE queue_entries
         SET priority = ?3,
             status = ?4,
             created_at = ?5,
             updated_at = ?6,
             payload_json = ?7
         WHERE message_id = ?1
           AND agent_id = ?2
           AND payload_json = ?8",
            params![
                record.message_id,
                record.agent_id,
                priority,
                status,
                timestamp(record.created_at),
                timestamp(record.updated_at),
                payload_json,
                expected_payload_json,
            ],
        )
        .context(QueueCompareAndSetSqlFailure)?;
    if changed == 1 {
        retire_terminal_timer_wake_with_audits_tx(tx, record, record.updated_at, actual_audits)?;
        let assigned_turn_id = assigned_turn_id_tx(tx, &record.agent_id, &record.message_id)?;
        let _ = bump_source_revision_tx(
            tx,
            SOURCE_OPERATOR,
            &record.message_id,
            &record.agent_id,
            assigned_turn_id.as_deref(),
            record.updated_at,
        )?;
        if let Some(turn_id) = assigned_turn_id.as_deref() {
            let _ = bump_turn_revision_tx(
                tx,
                &record.agent_id,
                turn_id,
                true,
                true,
                record.updated_at,
            )?;
        }
    }
    Ok(changed == 1)
}

pub(crate) fn queue_entry_transition(
    existing: &QueueEntryRecord,
    incoming: &QueueEntryRecord,
) -> Result<StateTransitionOutcome> {
    if existing == incoming {
        return Ok(StateTransitionOutcome::Idempotent);
    }
    if is_terminal_queue_entry_status(&existing.status) {
        if is_terminal_queue_entry_status(&incoming.status)
            && queue_entry_terminal_payload_eq(existing, incoming)
        {
            return Ok(StateTransitionOutcome::Idempotent);
        }
        return Err(RuntimeStateTransitionConflict::new(
            "queue entry",
            &existing.message_id,
            enum_string(&existing.status)?,
            enum_string(&incoming.status)?,
        )
        .into());
    }
    if incoming.updated_at < existing.updated_at {
        return Ok(StateTransitionOutcome::Idempotent);
    }
    Ok(StateTransitionOutcome::Applied)
}

pub(crate) fn wait_condition_transition(
    existing: &WaitConditionRecord,
    incoming: &WaitConditionRecord,
) -> Result<StateTransitionOutcome> {
    if existing == incoming {
        return Ok(StateTransitionOutcome::Idempotent);
    }
    if is_terminal_wait_condition_status(&existing.status) {
        if is_terminal_wait_condition_status(&incoming.status)
            && wait_condition_terminal_payload_eq(existing, incoming)
        {
            return Ok(StateTransitionOutcome::Idempotent);
        }
        return Err(RuntimeStateTransitionConflict::new(
            "wait condition",
            &existing.id,
            enum_string(&existing.status)?,
            enum_string(&incoming.status)?,
        )
        .into());
    }
    if incoming.updated_at < existing.updated_at {
        return Ok(StateTransitionOutcome::Idempotent);
    }
    let valid = matches!(
        (&existing.status, &incoming.status),
        (WaitConditionStatus::Active, WaitConditionStatus::Triggered)
            | (WaitConditionStatus::Active, WaitConditionStatus::Resolved)
            | (WaitConditionStatus::Active, WaitConditionStatus::Cancelled)
            | (WaitConditionStatus::Active, WaitConditionStatus::Expired)
            | (
                WaitConditionStatus::Triggered,
                WaitConditionStatus::Resolved
            )
            | (
                WaitConditionStatus::Triggered,
                WaitConditionStatus::Cancelled
            )
            | (WaitConditionStatus::Triggered, WaitConditionStatus::Expired)
    );
    if !valid {
        return Err(RuntimeStateTransitionConflict::new(
            "wait condition",
            &existing.id,
            enum_string(&existing.status)?,
            enum_string(&incoming.status)?,
        )
        .into());
    }
    Ok(StateTransitionOutcome::Applied)
}

fn is_terminal_queue_entry_status(status: &QueueEntryStatus) -> bool {
    matches!(
        status,
        QueueEntryStatus::Processed
            | QueueEntryStatus::Aborted
            | QueueEntryStatus::Dropped
            | QueueEntryStatus::Quarantined
    )
}

fn is_terminal_wait_condition_status(status: &WaitConditionStatus) -> bool {
    matches!(
        status,
        WaitConditionStatus::Resolved
            | WaitConditionStatus::Cancelled
            | WaitConditionStatus::Expired
    )
}

fn queue_entry_terminal_payload_eq(
    existing: &QueueEntryRecord,
    incoming: &QueueEntryRecord,
) -> bool {
    let mut existing = existing.clone();
    existing.updated_at = incoming.updated_at;
    existing == *incoming
}

fn wait_condition_terminal_payload_eq(
    existing: &WaitConditionRecord,
    incoming: &WaitConditionRecord,
) -> bool {
    let mut existing = existing.clone();
    existing.updated_at = incoming.updated_at;
    existing == *incoming
}

pub(crate) fn try_claim_queued_message_tx(
    tx: &Transaction<'_>,
    record: &QueueEntryRecord,
) -> Result<bool> {
    try_transition_claimable_message_tx(tx, record, QueueEntryStatus::Dequeued, true)
}

pub(crate) fn queue_entry_is_claimable_tx(
    tx: &Transaction<'_>,
    record: &QueueEntryRecord,
    include_interrupted: bool,
) -> Result<bool> {
    if super::provider_admission::source_revision_repair_retains_source_tx(
        tx,
        &record.agent_id,
        &record.message_id,
    )? {
        return Ok(false);
    }
    let status = tx
        .query_row(
            "SELECT status
             FROM queue_entries
             WHERE message_id = ?1 AND agent_id = ?2",
            params![record.message_id, record.agent_id],
            |row| row.get::<_, String>(0),
        )
        .optional()?;
    Ok(status.is_some_and(|status| {
        status == enum_string(&QueueEntryStatus::Queued).expect("queue status serializes")
            || (include_interrupted
                && status
                    == enum_string(&QueueEntryStatus::Interrupted)
                        .expect("queue status serializes"))
    }))
}

pub(crate) fn try_interject_queued_message_tx(
    tx: &Transaction<'_>,
    record: &QueueEntryRecord,
) -> Result<bool> {
    try_transition_claimable_message_tx(tx, record, QueueEntryStatus::Interjected, false)
}

fn try_transition_claimable_message_tx(
    tx: &Transaction<'_>,
    record: &QueueEntryRecord,
    target_status: QueueEntryStatus,
    include_interrupted: bool,
) -> Result<bool> {
    super::reclamation::ensure_work_admission_tx(tx, &record.agent_id)?;
    if !queue_entry_is_claimable_tx(tx, record, include_interrupted)? {
        return Ok(false);
    }
    let queued_status = enum_string(&QueueEntryStatus::Queued)?;
    let secondary_status = enum_string(if include_interrupted {
        &QueueEntryStatus::Interrupted
    } else {
        &QueueEntryStatus::Queued
    })?;
    let mut claimed = record.clone();
    claimed.status = target_status;
    let payload_json = serde_json::to_string(&claimed)?;
    let priority = enum_string(&claimed.priority)?;
    let status = enum_string(&claimed.status)?;
    let changed = tx.execute(
        "UPDATE queue_entries
         SET priority = ?3,
             status = ?4,
             created_at = ?5,
             updated_at = ?6,
             payload_json = ?7
         WHERE message_id = ?1
           AND agent_id = ?2
           AND status IN (?8, ?9)",
        params![
            claimed.message_id,
            claimed.agent_id,
            priority,
            status,
            timestamp(claimed.created_at),
            timestamp(claimed.updated_at),
            payload_json,
            queued_status,
            secondary_status,
        ],
    )?;
    if changed == 1 {
        let assigned_turn_id = assigned_turn_id_tx(tx, &claimed.agent_id, &claimed.message_id)?;
        let _ = bump_source_revision_tx(
            tx,
            SOURCE_OPERATOR,
            &claimed.message_id,
            &claimed.agent_id,
            assigned_turn_id.as_deref(),
            claimed.updated_at,
        )?;
        if let Some(turn_id) = assigned_turn_id.as_deref() {
            let _ = bump_turn_revision_tx(
                tx,
                &claimed.agent_id,
                turn_id,
                true,
                true,
                claimed.updated_at,
            )?;
        }
    }
    Ok(changed == 1)
}

pub(in crate::runtime_db) fn timer_tx(
    tx: &Transaction<'_>,
    timer_id: &str,
) -> Result<Option<TimerRecord>> {
    let mut statement = tx.prepare("SELECT payload_json FROM timers WHERE timer_id = ?1")?;
    let mut rows = statement.query([timer_id])?;
    rows.next()?.map(timer_row).transpose()
}

pub(crate) fn upsert_timer_tx(tx: &Transaction<'_>, record: &TimerRecord) -> Result<()> {
    upsert_timer_with_write_tx(tx, record).map(|_| ())
}

/// Content-only edit after the prepared transition proves the exact old record.
pub(in crate::runtime_db) fn edit_timer_content_tx(
    tx: &Transaction<'_>,
    record: &TimerRecord,
) -> Result<()> {
    let changed = tx.execute(
        "UPDATE timers SET summary=?3, payload_json=?4 WHERE timer_id=?1 AND agent_id=?2",
        params![
            record.id,
            record.agent_id,
            record.content.instruction,
            serde_json::to_string(record)?,
        ],
    )?;
    anyhow::ensure!(changed == 1, "Timer content edit lost its target");
    Ok(())
}

/// Called only after the prepared Timer transition proves the exact old record.
pub(in crate::runtime_db) fn reschedule_timer_tx(
    tx: &Transaction<'_>,
    record: &TimerRecord,
    changed_at: DateTime<Utc>,
) -> Result<()> {
    let status = match record.status {
        TimerStatus::Active => "active",
        TimerStatus::Paused => "paused",
        _ => anyhow::bail!("timer reschedule target is not live"),
    };
    let changed = tx.execute(
        "UPDATE timers SET status=?3, next_fire_at=?4, updated_at=?5, payload_json=?6
         WHERE timer_id=?1 AND agent_id=?2",
        params![
            record.id,
            record.agent_id,
            status,
            record.next_fire_at.map(timer_sql_timestamp).transpose()?,
            timer_sql_timestamp(changed_at)?,
            serde_json::to_string(record)?,
        ],
    )?;
    anyhow::ensure!(changed == 1, "timer disappeared during reschedule");
    Ok(())
}

pub(crate) fn upsert_timer_with_write_tx(
    tx: &Transaction<'_>,
    record: &TimerRecord,
) -> Result<bool> {
    upsert_timer_updated_at_with_write_tx(tx, record, timer_updated_at(record))
}

fn upsert_timer_updated_at_tx(
    tx: &Transaction<'_>,
    record: &TimerRecord,
    updated_at: DateTime<Utc>,
) -> Result<()> {
    upsert_timer_updated_at_with_write_tx(tx, record, updated_at).map(|_| ())
}

fn upsert_timer_updated_at_with_write_tx(
    tx: &Transaction<'_>,
    record: &TimerRecord,
    updated_at: DateTime<Utc>,
) -> Result<bool> {
    if record.status == TimerStatus::Active {
        super::reclamation::ensure_work_admission_tx(tx, &record.agent_id)?;
    }
    let payload_json = serde_json::to_string(record)?;
    let status = match record.status {
        TimerStatus::Active => "active",
        TimerStatus::Paused => "paused",
        TimerStatus::Cancelled => "cancelled",
        TimerStatus::Completed => "completed",
    };
    let created_at = timer_sql_timestamp(record.created_at)?;
    let next_fire_at = record.next_fire_at.map(timer_sql_timestamp).transpose()?;
    let last_fired_at = record.last_fired_at.map(timer_sql_timestamp).transpose()?;
    let updated_at = timer_sql_timestamp(updated_at)?;
    let changed = tx.execute(
        "INSERT INTO timers (
            timer_id, agent_id, status, summary, created_at, duration_ms,
            interval_ms, repeat, next_fire_at, last_fired_at, fire_count,
            updated_at, payload_json
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
         ON CONFLICT(timer_id) DO UPDATE SET
            agent_id = excluded.agent_id,
            status = excluded.status,
            summary = excluded.summary,
            created_at = excluded.created_at,
            duration_ms = excluded.duration_ms,
            interval_ms = excluded.interval_ms,
            repeat = excluded.repeat,
            next_fire_at = excluded.next_fire_at,
            last_fired_at = excluded.last_fired_at,
            fire_count = excluded.fire_count,
            updated_at = excluded.updated_at,
            payload_json = excluded.payload_json
         WHERE NOT (timers.status = 'cancelled' AND excluded.status = 'active')
           AND (
             excluded.fire_count > timers.fire_count
             OR (
                excluded.fire_count = timers.fire_count
                AND (
                    CASE excluded.status
                        WHEN 'active' THEN 0
                        WHEN 'cancelled' THEN 1
                        WHEN 'completed' THEN 2
                        ELSE 0
                    END
                    > CASE timers.status
                        WHEN 'active' THEN 0
                        WHEN 'cancelled' THEN 1
                        WHEN 'completed' THEN 2
                        ELSE 0
                    END
                    OR (
                        excluded.status = timers.status
                        AND excluded.updated_at >= timers.updated_at
                    )
                )
             )
           )",
        params![
            record.id,
            record.agent_id,
            status,
            record.content.instruction,
            created_at,
            record.duration_ms as i64,
            record.interval_ms.map(|value| value as i64),
            i64::from(record.repeat),
            next_fire_at,
            last_fired_at,
            record.fire_count as i64,
            updated_at,
            payload_json,
        ],
    )?;
    Ok(changed == 1)
}

fn timer_sql_timestamp(value: DateTime<Utc>) -> Result<String> {
    Ok(timestamp(value))
}

pub(crate) fn committed_turn_record_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    turn_id: &str,
) -> Result<CommittedTurnRecord> {
    let payload: String = tx.query_row(
        "SELECT payload_json FROM turn_records WHERE agent_id = ?1 AND turn_id = ?2",
        params![agent_id, turn_id],
        |row| row.get(0),
    )?;
    let record = decode_turn_record_payload(&payload)?;
    anyhow::ensure!(
        record.agent_id == agent_id && record.turn_id == turn_id,
        "committed Turn scope mismatch for {turn_id}"
    );
    let mut input_assignments = Vec::new();
    let mut affected_source_revisions = Vec::new();
    let mut affected_turn_ids = BTreeSet::from([turn_id.to_string()]);
    for message_id in record.input_message_ids.iter().collect::<BTreeSet<_>>() {
        let (assigned_turn_id, revision, assigned_at): (String, i64, String) = tx.query_row(
            "SELECT turn_id, revision, assigned_at FROM conversation_input_assignments WHERE agent_id = ?1 AND message_id = ?2",
            params![agent_id, message_id], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        ).with_context(|| format!("reading committed input assignment for {message_id}"))?;
        affected_turn_ids.insert(assigned_turn_id.clone());
        let (source_agent_id, source_turn_id, source_revision, activity_seq, updated_at): (
            String,
            Option<String>,
            i64,
            Option<i64>,
            String,
        ) = tx
            .query_row(
                "SELECT agent_id, turn_id, revision, activity_seq, updated_at
                 FROM conversation_source_revisions WHERE source_kind = ?1 AND source_id = ?2",
                params![SOURCE_OPERATOR, message_id],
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
            .with_context(|| {
                format!("reading committed input source projection for {message_id}")
            })?;
        anyhow::ensure!(
            source_agent_id == agent_id
                && source_turn_id.as_deref() == Some(assigned_turn_id.as_str()),
            "committed input source projection scope mismatch for {message_id}"
        );
        affected_source_revisions.push(CommittedConversationSourceRevision {
            agent_id: source_agent_id,
            source_kind: SOURCE_OPERATOR.into(),
            source_id: message_id.clone(),
            turn_id: source_turn_id,
            revision: u64::try_from(source_revision)?,
            activity_seq: activity_seq.map(u64::try_from).transpose()?,
            updated_at: parse_timestamp(&updated_at)?,
        });
        input_assignments.push(CommittedTurnInputAssignment {
            agent_id: agent_id.into(),
            message_id: message_id.clone(),
            turn_id: assigned_turn_id,
            revision: u64::try_from(revision)?,
            assigned_at: parse_timestamp(&assigned_at)?,
        });
    }
    let mut affected_turn_revisions = Vec::new();
    for affected_turn_id in affected_turn_ids {
        let (summary, detail, result_settled, updated_at): (i64, i64, bool, String) = tx
            .query_row(
                "SELECT summary_revision, detail_revision, result_settled, updated_at
             FROM conversation_turn_revisions WHERE agent_id = ?1 AND turn_id = ?2",
                params![agent_id, affected_turn_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .with_context(|| format!("reading committed Turn projection for {affected_turn_id}"))?;
        affected_turn_revisions.push(CommittedConversationTurnRevision {
            agent_id: agent_id.into(),
            turn_id: affected_turn_id,
            revision: super::conversation::ConversationTurnRevision {
                summary: u64::try_from(summary)?,
                detail: u64::try_from(detail)?,
                result_settled,
            },
            updated_at: parse_timestamp(&updated_at)?,
        });
    }
    let revision = affected_turn_revisions
        .iter()
        .find(|projection| projection.turn_id == turn_id)
        .ok_or_else(|| anyhow!("requested Turn projection missing from committed facts"))?
        .revision;
    Ok(CommittedTurnRecord {
        record,
        input_assignments,
        revision,
        affected_source_revisions,
        affected_turn_revisions,
    })
}

pub(crate) fn timer_updated_at(record: &TimerRecord) -> DateTime<Utc> {
    record
        .last_fired_at
        .or(record.next_fire_at)
        .unwrap_or(record.created_at)
}

pub(crate) fn projected_agent_state_on(
    connection: &Connection,
    agent_id: &str,
) -> Result<Option<AgentState>> {
    let mut statement = connection.prepare(
        "SELECT s.payload_json,
           (SELECT COUNT(*) FROM queue_entries q
            WHERE q.agent_id=s.agent_id AND q.status IN ('queued','interrupted'))
         FROM agent_states s WHERE s.agent_id=?1",
    )?;
    let mut rows = statement.query([agent_id])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let payload = borrowed_sql_text(row, 0)?;
    Ok(Some(decode_agent_state_projection(payload, row.get(1)?)?))
}

pub(super) fn decode_agent_state_projection(payload: &str, pending: usize) -> Result<AgentState> {
    let mut state = decode_agent_state_payload(payload)?;
    state.pending = pending;
    Ok(state)
}

pub(crate) fn decode_agent_state_payload(payload: &str) -> Result<AgentState> {
    serde_json::from_str(payload).context("decoding agent state payload from runtime db")
}

pub(crate) fn decode_workspace_occupancy_payload(
    payload: &str,
) -> Result<WorkspaceOccupancyRecord> {
    serde_json::from_str(payload).context("decoding workspace occupancy payload from runtime db")
}

pub(crate) use holon_storage::agent_registry::decode_agent_identity_payload;

/// Drives an identity to the canonical deleted tombstone during deletion
/// finalization; returns `true` when a registry write was performed. The
/// stored payload text is canonicalized even when the decoded status is
/// already `Deleted`: legacy rows can carry the pre-rename `archived` text,
/// which the observer-sync reservation invariants compare literally, so a
/// tombstone that is never rewritten keeps those invariants violated
/// forever.
fn ensure_deleted_tombstone_tx(
    tx: &Transaction<'_>,
    identity: &mut AgentIdentityRecord,
    stored_status: &str,
    now: DateTime<Utc>,
) -> Result<bool> {
    if identity.status == AgentRegistryStatus::Deleted
        && stored_status == enum_string(&AgentRegistryStatus::Deleted)?
        && identity.deleted_at.is_some()
    {
        return Ok(false);
    }
    identity.status = AgentRegistryStatus::Deleted;
    if identity.deleted_at.is_none() {
        identity.deleted_at = Some(now);
    }
    identity.updated_at = now;
    identity.revision = identity.revision.saturating_add(1);
    upsert_agent_identity_tx(tx, identity)?;
    Ok(true)
}

pub(crate) fn decode_work_item_delegation_payload(
    payload: &str,
) -> Result<WorkItemDelegationRecord> {
    serde_json::from_str(payload).context("decoding work item delegation payload from runtime db")
}

pub(crate) use holon_storage::episode_continuity::{
    context_episode_by_id_on, decode_context_episode_payload,
};

pub(crate) fn decode_operator_notification_payload(
    payload: &str,
) -> Result<OperatorNotificationRecord> {
    serde_json::from_str(payload).context("decoding operator notification payload from runtime db")
}

pub(crate) fn decode_operator_transport_binding_payload(
    payload: &str,
) -> Result<OperatorTransportBinding> {
    serde_json::from_str(payload)
        .context("decoding operator transport binding payload from runtime db")
}

pub(crate) fn decode_operator_delivery_record_payload(
    payload: &str,
) -> Result<OperatorDeliveryRecord> {
    serde_json::from_str(payload)
        .context("decoding operator delivery record payload from runtime db")
}

fn upsert_agent_bootstrap_tx(tx: &Transaction<'_>, record: &AgentBootstrapRecord) -> Result<()> {
    let payload_json = serde_json::to_string(record)?;
    let status = enum_string(&record.summary().status)?;
    tx.execute(
        "INSERT INTO agent_bootstraps (
            agent_id, status, revision, created_at, updated_at, payload_json
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(agent_id) DO UPDATE SET
            status = excluded.status,
            revision = excluded.revision,
            created_at = excluded.created_at,
            updated_at = excluded.updated_at,
            payload_json = excluded.payload_json
         WHERE excluded.revision > agent_bootstraps.revision",
        params![
            record.agent_id,
            status,
            record.revision,
            timestamp(record.created_at),
            timestamp(record.updated_at),
            payload_json,
        ],
    )?;
    Ok(())
}

pub(crate) fn decode_queue_entry_payload(payload: &str) -> Result<QueueEntryRecord> {
    serde_json::from_str(payload).context("decoding queue entry payload from runtime db")
}

pub(crate) fn decode_wait_condition_payload(payload: &str) -> Result<WaitConditionRecord> {
    serde_json::from_str(payload).context("decoding wait condition payload from runtime db")
}

pub(crate) fn decode_timer_payload(payload: &str) -> Result<TimerRecord> {
    serde_json::from_str(payload).context("decoding timer payload from runtime db")
}

// Plain persistence reads rely on the caller's original material holder.
// Inspection without an active phase remains unaccounted and unqualified.
fn timer_row(row: &rusqlite::Row<'_>) -> Result<TimerRecord> {
    let payload = row.get_ref(0)?.as_str()?;
    decode_timer_payload(payload)
}

fn timer_list_on(
    connection: &rusqlite::Connection,
    sql: &str,
    params: impl rusqlite::Params,
) -> Result<Vec<TimerRecord>> {
    let mut statement = connection.prepare(sql)?;
    let mut rows = statement.query(params)?;
    let mut records = Vec::new();
    while let Some(row) = rows.next()? {
        records.push(timer_row(row)?);
    }
    Ok(records)
}

pub(crate) fn borrowed_payload<'row>(row: &'row rusqlite::Row<'_>) -> Result<&'row str> {
    let value = row.get_ref(0)?;
    Ok(value.as_str().map_err(|error| match error {
        rusqlite::types::FromSqlError::InvalidType => rusqlite::Error::InvalidColumnType(
            0,
            row.as_ref().column_name(0).unwrap_or("").to_owned(),
            value.data_type(),
        ),
        rusqlite::types::FromSqlError::Other(error) => {
            rusqlite::Error::FromSqlConversionFailure(0, value.data_type(), error)
        }
        error => rusqlite::Error::FromSqlConversionFailure(0, value.data_type(), Box::new(error)),
    })?)
}

// The caller owns the active phase through its returned records. Legacy
// inspection without a phase remains unqualified; do not create a detached one.
fn external_trigger_on(
    connection: &rusqlite::Connection,
    sql: &str,
    params: impl rusqlite::Params,
) -> Result<Option<ExternalTriggerRecord>> {
    let mut statement = connection.prepare(sql)?;
    let mut rows = statement.query(params)?;
    rows.next()?.map(external_trigger_row).transpose()
}

fn external_trigger_row(row: &rusqlite::Row<'_>) -> Result<ExternalTriggerRecord> {
    let payload = row.get_ref(0)?.as_str()?;
    decode_external_trigger_payload(payload)
}

pub(crate) fn context_recent_evidence_on(
    connection: &rusqlite::Connection,
    kind: EvidenceKind,
    agent_id: &str,
    limit: usize,
) -> Result<Vec<EvidencePayloadRow>> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    holon_storage::evidence::context_recent_evidence_on(
        connection,
        kind,
        agent_id,
        limit,
        |row, records| {
            let payload = borrowed_sql_text(row, 0)?;
            reserve_source_vec_slot(records)?;
            records.push(EvidencePayloadRow {
                payload_json: payload.to_owned(),
            });
            Ok(())
        },
    )
}

use holon_storage::retention_config::SCHEDULER_EVENT_WINDOW;

// Both loaded and cold schedulers need metadata, not the Event body capability.
// Limit before filtering: an older error outside the original window is irrelevant.
pub(crate) fn scheduler_latest_runtime_error_on(
    connection: &rusqlite::Connection,
    agent_id: &str,
) -> Result<Option<DateTime<Utc>>> {
    Ok(scheduler_event_facts_on(connection, agent_id)?.latest_runtime_error)
}

pub(super) fn scheduler_event_facts_on(
    connection: &rusqlite::Connection,
    agent_id: &str,
) -> Result<super::current_query::SchedulerEventFacts> {
    let mut query = connection.prepare(
        "SELECT event_seq,kind,created_at FROM audit_events WHERE agent_id=?1
         ORDER BY event_seq DESC,created_at DESC LIMIT ?2",
    )?;
    let mut rows = query.query(params![agent_id, SCHEDULER_EVENT_WINDOW])?;
    let mut event_cursor = 0;
    let mut latest = None;
    while let Some(row) = rows.next()? {
        if event_cursor == 0 {
            event_cursor = row.get(0)?;
        }
        let kind = borrowed_sql_text(row, 1)?;
        let timestamp = borrowed_sql_text(row, 2)?;
        let at = parse_timestamp(timestamp)?;
        if kind == "runtime_error" {
            latest = Some(latest.map_or(at, |previous: DateTime<Utc>| previous.max(at)));
        }
    }
    Ok(super::current_query::SchedulerEventFacts {
        event_cursor,
        latest_runtime_error: latest,
    })
}

pub(crate) fn audit_event_records(
    statement: &mut rusqlite::Statement<'_>,
    params: impl rusqlite::Params,
) -> Result<Vec<AuditEvent>> {
    let mut rows = statement.query(params)?;
    let mut records = Vec::new();
    while let Some(row) = rows.next()? {
        let payload = borrowed_sql_text(row, 0)?;
        reserve_source_vec_slot(&mut records)?;
        records.push(serde_json::from_str(payload)?);
    }
    Ok(records)
}

// Focused qualification fixtures use these non-receipted adapters. Production
// evidence writes use the prepared whole-transaction command.
#[cfg(test)]
impl TurnRecordRepository<'_> {
    pub(crate) fn upsert_in_scope(
        &self,
        scope: &crate::runtime::resident_input_evidence::InputEvidenceScope,
        record: &TurnRecord,
    ) -> Result<super::input_evidence_writes::InputEvidenceCommit<CommittedTurnRecord>> {
        self.db.transaction_with_context(TURN_RECORDS_UPSERT, |tx| {
            super::input_evidence_writes::validate_input_evidence_scope_tx(
                tx,
                scope,
                &record.agent_id,
            )?;
            let mut writer =
                super::scoped_input_writes::ScopedInputWriter::new(tx, Some(scope), None);
            writer.upsert_turn_record(tx, record)?;
            let actual = committed_turn_record_tx(tx, &record.agent_id, &record.turn_id)?;
            let facts = [
                super::input_evidence_snapshot::CanonicalInputEvidence::Turn(actual.record.clone()),
            ];
            super::input_evidence_writes::acknowledge_input_evidence_tx(tx, scope, actual, &facts)
        })
    }
}
#[cfg(test)]
impl MessageRepository<'_> {
    pub(crate) fn upsert_in_scope(
        &self,
        scope: &crate::runtime::resident_input_evidence::InputEvidenceScope,
        record: &MessageEnvelope,
    ) -> Result<super::input_evidence_writes::InputEvidenceCommit<MessageEnvelope>> {
        self.upsert_with_index_changes_in_scope(scope, record, &[])
    }
    pub(crate) fn upsert_with_index_changes_in_scope(
        &self,
        scope: &crate::runtime::resident_input_evidence::InputEvidenceScope,
        record: &MessageEnvelope,
        changes: &[RuntimeIndexChange],
    ) -> Result<super::input_evidence_writes::InputEvidenceCommit<MessageEnvelope>> {
        self.db.transaction_with_context(MESSAGES_UPSERT, |tx| {
            super::input_evidence_writes::validate_input_evidence_scope_tx(
                tx,
                scope,
                &record.agent_id,
            )?;
            let mut writer =
                super::scoped_input_writes::ScopedInputWriter::new(tx, Some(scope), None);
            writer.upsert_message(tx, record)?;
            insert_runtime_index_changes_tx(tx, changes)?;
            let actual = committed_message_tx(tx, &record.agent_id, &record.id)?;
            let facts =
                [super::input_evidence_snapshot::CanonicalInputEvidence::Message(actual.clone())];
            super::input_evidence_writes::acknowledge_input_evidence_tx(tx, scope, actual, &facts)
        })
    }
    pub(crate) fn append_with_index_changes_in_scope(
        &self,
        scope: &crate::runtime::resident_input_evidence::InputEvidenceScope,
        record: &MessageEnvelope,
        changes: &[RuntimeIndexChange],
    ) -> Result<super::input_evidence_writes::InputEvidenceCommit<MessageEnvelope>> {
        self.db.transaction_with_context(MESSAGES_APPEND, |tx| {
            super::input_evidence_writes::validate_input_evidence_scope_tx(
                tx,
                scope,
                &record.agent_id,
            )?;
            let mut writer =
                super::scoped_input_writes::ScopedInputWriter::new(tx, Some(scope), None);
            let (stored, inserted) = writer.append_message(tx, record)?;
            if inserted {
                insert_runtime_index_changes_tx(tx, changes)?;
            }
            let actual = committed_message_tx(tx, &stored.agent_id, &stored.id)?;
            let fact =
                super::input_evidence_snapshot::CanonicalInputEvidence::Message(actual.clone());
            super::input_evidence_writes::acknowledge_input_append_tx(
                tx, scope, actual, fact, inserted,
            )
        })
    }
}
#[cfg(test)]
impl TranscriptRepository<'_> {
    pub(crate) fn upsert_in_scope(
        &self,
        scope: &crate::runtime::resident_input_evidence::InputEvidenceScope,
        record: &TranscriptEntry,
    ) -> Result<super::input_evidence_writes::InputEvidenceCommit<TranscriptEntry>> {
        self.db.transaction_with_context(TRANSCRIPTS_UPSERT, |tx| {
            super::input_evidence_writes::validate_input_evidence_scope_tx(
                tx,
                scope,
                &record.agent_id,
            )?;
            let mut writer =
                super::scoped_input_writes::ScopedInputWriter::new(tx, Some(scope), None);
            writer.upsert_transcript_entry(tx, record)?;
            let actual = committed_transcript_tx(tx, &record.agent_id, &record.id)?;
            let facts = [
                super::input_evidence_snapshot::CanonicalInputEvidence::Transcript(actual.clone()),
            ];
            super::input_evidence_writes::acknowledge_input_evidence_tx(tx, scope, actual, &facts)
        })
    }
    pub(crate) fn append_in_scope(
        &self,
        scope: &crate::runtime::resident_input_evidence::InputEvidenceScope,
        record: &TranscriptEntry,
    ) -> Result<super::input_evidence_writes::InputEvidenceCommit<TranscriptEntry>> {
        self.db.transaction_with_context(TRANSCRIPTS_APPEND, |tx| {
            super::input_evidence_writes::validate_input_evidence_scope_tx(
                tx,
                scope,
                &record.agent_id,
            )?;
            let mut writer =
                super::scoped_input_writes::ScopedInputWriter::new(tx, Some(scope), None);
            let (_, inserted) = writer.append_transcript_entry(tx, record)?;
            let actual = committed_transcript_tx(tx, &record.agent_id, &record.id)?;
            let fact =
                super::input_evidence_snapshot::CanonicalInputEvidence::Transcript(actual.clone());
            super::input_evidence_writes::acknowledge_input_append_tx(
                tx, scope, actual, fact, inserted,
            )
        })
    }
}
#[cfg(test)]
impl EvidenceRepository<'_> {
    pub(crate) fn append_message_in_scope(
        &self,
        scope: &crate::runtime::resident_input_evidence::InputEvidenceScope,
        record: &MessageEnvelope,
    ) -> Result<super::input_evidence_writes::InputEvidenceCommit<MessageEnvelope>> {
        self.db.transaction_with_context(MESSAGES_APPEND, |tx| {
            super::input_evidence_writes::validate_input_evidence_scope_tx(
                tx,
                scope,
                &record.agent_id,
            )?;
            let mut writer =
                super::scoped_input_writes::ScopedInputWriter::new(tx, Some(scope), None);
            writer.insert_message_evidence(tx, record)?;
            let actual = committed_message_tx(tx, &record.agent_id, &record.id)?;
            let facts =
                [super::input_evidence_snapshot::CanonicalInputEvidence::Message(actual.clone())];
            super::input_evidence_writes::acknowledge_input_evidence_tx(tx, scope, actual, &facts)
        })
    }
    pub(crate) fn append_transcript_entry_in_scope(
        &self,
        scope: &crate::runtime::resident_input_evidence::InputEvidenceScope,
        record: &TranscriptEntry,
    ) -> Result<super::input_evidence_writes::InputEvidenceCommit<TranscriptEntry>> {
        self.db.transaction_with_context(TRANSCRIPTS_APPEND, |tx| {
            super::input_evidence_writes::validate_input_evidence_scope_tx(
                tx,
                scope,
                &record.agent_id,
            )?;
            let mut writer =
                super::scoped_input_writes::ScopedInputWriter::new(tx, Some(scope), None);
            writer.insert_transcript_evidence(tx, record)?;
            let actual = committed_transcript_tx(tx, &record.agent_id, &record.id)?;
            let facts = [
                super::input_evidence_snapshot::CanonicalInputEvidence::Transcript(actual.clone()),
            ];
            super::input_evidence_writes::acknowledge_input_evidence_tx(tx, scope, actual, &facts)
        })
    }
    pub(crate) fn append_tool_execution_in_scope(
        &self,
        scope: &crate::runtime::resident_input_evidence::InputEvidenceScope,
        record: &ToolExecutionRecord,
        changes: &[RuntimeIndexChange],
    ) -> Result<super::input_evidence_writes::InputEvidenceCommit<()>> {
        let context = RuntimeDbWriteContext::sync("tool_executions.append", "tool_executions");
        self.db.transaction_with_context(context, |tx| {
            super::input_evidence_writes::validate_input_evidence_scope_tx(
                tx,
                scope,
                &record.agent_id,
            )?;
            let mut writer =
                super::scoped_input_writes::ScopedInputWriter::new(tx, Some(scope), None);
            writer.insert_tool_evidence(tx, record)?;
            insert_runtime_index_changes_tx(tx, changes)?;
            let actual = committed_tool_tx(tx, &record.agent_id, &record.id)?;
            let facts =
                [super::input_evidence_snapshot::CanonicalInputEvidence::ToolExecution(actual)];
            super::input_evidence_writes::acknowledge_input_evidence_tx(tx, scope, (), &facts)
        })
    }
    pub(crate) fn append_brief_in_scope(
        &self,
        scope: &crate::runtime::resident_input_evidence::InputEvidenceScope,
        record: &BriefRecord,
        changes: &[RuntimeIndexChange],
    ) -> Result<super::input_evidence_writes::InputEvidenceCommit<BriefRecord>> {
        self.db.transaction_with_context(BRIEFS_APPEND, |tx| {
            super::input_evidence_writes::validate_input_evidence_scope_tx(
                tx,
                scope,
                &record.agent_id,
            )?;
            let mut writer =
                super::scoped_input_writes::ScopedInputWriter::new(tx, Some(scope), None);
            writer.insert_brief_evidence(tx, record)?;
            insert_runtime_index_changes_tx(tx, changes)?;
            let actual = committed_brief_tx(tx, &record.agent_id, &record.id)?;
            let facts =
                [super::input_evidence_snapshot::CanonicalInputEvidence::Brief(actual.clone())];
            super::input_evidence_writes::acknowledge_input_evidence_tx(tx, scope, actual, &facts)
        })
    }
    pub(crate) fn append_brief_with_created_event_in_scope(
        &self,
        scope: &crate::runtime::resident_input_evidence::InputEvidenceScope,
        agent_id: Option<&str>,
        record: &BriefRecord,
        event: &AuditEvent,
        changes: &[RuntimeIndexChange],
    ) -> Result<
        super::input_evidence_writes::InputEvidenceCommit<super::evidence::BriefCreatedCommit>,
    > {
        self.db.transaction_with_context(BRIEFS_APPEND, |tx| {
            super::input_evidence_writes::validate_input_evidence_scope_tx(
                tx,
                scope,
                &record.agent_id,
            )?;
            anyhow::ensure!(
                agent_id == Some(scope.agent_id.as_str()),
                "Brief audit owner differs from reserved input scope"
            );
            let mut writer =
                super::scoped_input_writes::ScopedInputWriter::new(tx, Some(scope), None);
            let actual =
                writer.append_brief_with_created_event(tx, agent_id, record, event, changes)?;
            let facts = [
                super::input_evidence_snapshot::CanonicalInputEvidence::Brief(actual.brief.clone()),
            ];
            super::input_evidence_writes::acknowledge_input_evidence_tx(tx, scope, actual, &facts)
        })
    }
}

pub(crate) fn upsert_turn_record_tx(tx: &Transaction<'_>, record: &TurnRecord) -> Result<()> {
    holon_storage::turn::upsert_turn_record_tx(tx, record, &super::conversation::REVISION_WRITES)
}

pub(crate) fn finalize_deletion_job_tx(
    tx: &rusqlite::Transaction<'_>,
    job: &AgentDeletionJob,
) -> Result<(AgentIdentityRecord, AgentDeletionJob)> {
    let job_payload = tx
        .query_row(
            "SELECT payload_json FROM agent_deletion_jobs WHERE deletion_id = ?1",
            [&job.deletion_id],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .ok_or_else(|| anyhow!("deletion job {} not found", job.deletion_id))?;
    let mut completed_job: AgentDeletionJob =
        serde_json::from_str(&job_payload).context("decoding deletion job for finalization")?;
    let payload = tx
        .query_row(
            "SELECT payload_json,
                            COALESCE(json_extract(payload_json, '$.status'), '')
                     FROM agent_identities WHERE agent_id = ?1",
            [&completed_job.agent_id],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )
        .optional()?
        .ok_or_else(|| anyhow!("agent {} not found", completed_job.agent_id))?;
    let (payload, stored_status) = payload;
    let mut identity = decode_agent_identity_payload(&payload)?;
    if completed_job.status == AgentDeletionStatus::Completed {
        // Idempotent re-entry: the job already reached its terminal
        // state, but the registry entry must still converge to the
        // same terminal state. Legacy rows can carry the pre-rename
        // `archived` status text (decoded as `Deleted` above), and a
        // crash window can leave `Deleting`; either shape keeps the
        // completed-deletion invariant violated forever, so drive the
        // entry to the canonical tombstone here. A sanctioned
        // reincarnation (active identity with a reincarnation
        // reservation source) is exempt: tombstoning it here would
        // destroy the re-created agent its completed predecessor
        // sanctioned.
        let reservation_source: Option<String> = tx
            .query_row(
                "SELECT source FROM agent_identity_reservations WHERE agent_id = ?1",
                [&completed_job.agent_id],
                |row| row.get(0),
            )
            .optional()?;
        let sanctioned_reincarnation = identity.status == AgentRegistryStatus::Active
            && reservation_source.as_deref() == Some("reincarnation");
        if sanctioned_reincarnation {
            // The completed predecessor job is already terminal and
            // the living incarnation owns the registry, reservation,
            // and supervision state: converge nothing.
            return Ok((identity, completed_job));
        }
        let now = std::cmp::max(
            Utc::now(),
            std::cmp::max(identity.updated_at, completed_job.updated_at)
                + chrono::Duration::nanoseconds(1),
        );
        ensure_deleted_tombstone_tx(tx, &mut identity, &stored_status, now)?;
        transition_supervision_state_tx(
            tx,
            &completed_job.agent_id,
            AgentSupervisionState::Closed,
            identity.revision,
            identity.updated_at,
        )?;
        return Ok((identity, completed_job));
    }
    if completed_job.mode == AgentDeletionMode::CleanupRepair {
        anyhow::ensure!(
            identity.status == AgentRegistryStatus::Deleted,
            "cleanup-repair job {} requires a deleted identity, found {:?}",
            completed_job.deletion_id,
            identity.status
        );
    }
    let now = std::cmp::max(
        Utc::now(),
        std::cmp::max(identity.updated_at, completed_job.updated_at)
            + chrono::Duration::nanoseconds(1),
    );
    super::agent_deletion_cleanup::reconcile_and_verify_finalize_cleanup_tx(
        tx,
        &identity,
        &completed_job,
        now,
    )?;
    super::agent_deletion_cleanup::handoff::complete_tx(tx, &completed_job, &identity)?;
    // Home has reclaimed this generation's directories. Until now
    // these rows have been the commit-time read fence for its files.
    tx.execute(
        &format!(
            "DELETE FROM {} WHERE agent_id = ?1",
            super::agent_deletion_cleanup::FINALIZE_ARTIFACT_TABLE,
        ),
        [&completed_job.agent_id],
    )?;
    ensure_deleted_tombstone_tx(tx, &mut identity, &stored_status, now)?;
    transition_supervision_state_tx(
        tx,
        &completed_job.agent_id,
        AgentSupervisionState::Closed,
        identity.revision,
        identity.updated_at,
    )?;
    completed_job.status = AgentDeletionStatus::Completed;
    completed_job.phase = AgentDeletionPhase::Finalize;
    completed_job.last_error = None;
    completed_job.next_attempt_at = None;
    // A completed job carries no open operator ask; historical residue from a
    // pre-#6013 terminalizer must not survive finalization.
    completed_job.required_input = None;
    completed_job.updated_at = now;
    completed_job.completed_at = Some(now);
    let payload_json = serde_json::to_string(&completed_job)?;
    let updated = tx.execute(
        "UPDATE agent_deletion_jobs
                 SET status = ?1, phase = ?2, updated_at = ?3,
                     completed_at = ?4, next_attempt_at = ?5, payload_json = ?6
                 WHERE deletion_id = ?7 AND agent_id = ?8",
        params![
            enum_string(&completed_job.status)?,
            enum_string(&completed_job.phase)?,
            timestamp(completed_job.updated_at),
            completed_job.completed_at.map(timestamp),
            completed_job.next_attempt_at.map(timestamp),
            payload_json,
            completed_job.deletion_id,
            completed_job.agent_id,
        ],
    )?;
    anyhow::ensure!(
        updated == 1,
        "deletion job {} not found for finalization",
        completed_job.deletion_id
    );
    sync_force_delete_audit_job_state_tx(tx, &completed_job)?;
    Ok((identity, completed_job))
}
