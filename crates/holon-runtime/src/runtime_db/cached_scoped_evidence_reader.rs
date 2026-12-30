//! Zero-DDL incarnation-scoped `InputEvidence` reader backed by one coherent
//! `DEFERRED` SQLite transaction and `VersionedEvidenceCache` (`#6049`, Stage 2A).
//!
//! Safety & scoping guarantees (`rfc-versioned-kv-context-cache` Phase 2):
//! - Requires a validated [`ContextScopeRead`] proving `(agent_id, identity_incarnation)`,
//!   lifecycle status (`ScopeLiveness`), and optional expected `control_revision`.
//! - Every window selector, turn-transcript selector, protocol-root selector, and
//!   point/batch record lookup enforces `(agent_id, identity_incarnation)` and
//!   `input_evidence_prune_tombstones` exclusion—fixing `ContextDurableRead`'s
//!   legacy `agent_id`-only non-incarnation queries.
//! - Cache hits still verify `input_evidence_prune_tombstones`, full per-family
//!   [`EvidenceBodyVersion`] vectors (`Turn` `conversation_turn_revisions` +
//!   redaction/terminal headers), live `Message` turn assignments from
//!   `conversation_input_assignments` (filtered for present scoped `Turn` bodies),
//!   and live `Attempt` turn-attachment proofs (`attempt_turn::for_load`).
//! - Unqualified rows (foreign/prior `identity_incarnation` or `NULL`
//!   `input_evidence_revision`) surface typed [`ScopedEvidenceReadError::UnqualifiedRecord`]
//!   errors rather than being misclassified as prune tombstones or leaked across
//!   incarnations.
//! - When resident cross-domain [`CapturedWork`] or [`CapturedTasks`] snapshots
//!   are attached, verifies `work_domain_current.revision` /
//!   `task_domain_current.revision` inside the same `DEFERRED` transaction.

use std::{
    borrow::Cow,
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use anyhow::{ensure, Result};
use rusqlite::{params, OptionalExtension, Transaction};
use thiserror::Error;

use crate::{
    domain::execution_protocol::{
        assert_invariants, ExecutionAttempt, ExecutionAttemptState, ExecutionProtocolState,
    },
    runtime::{
        resident_input_evidence::{
            InputEvidenceFamily as Family, InputEvidenceKey as Key, InputEvidenceScope,
            InputWindowSelector, PreparedInputEvidence, QualifiedInputEvidence,
            ToolContextProjection,
        },
        resident_task::{CapturedTasks, TaskReadError},
        resident_work::{CapturedWork, WorkCompletionDeliveries},
        task_reads::{active_task_records, admitted_results},
        versioned_domain::ScopeLiveness,
    },
    storage::WorkQueueReadModel,
    types::{
        AgentRegistryStatus, AgentState, BriefContentSource, BriefKind, BriefRecord,
        ExternalTriggerRecord, IdleInputBatchItem, MessageEnvelope, TaskRecord, TranscriptEntry,
        TranscriptEntryKind, TurnOwner, TurnRecord, WaitConditionRecord, WorkItemRecord,
    },
};

use super::{
    context_inputs::{
        prepare_admitted_settlement_inputs, AdmittedSettlementInput, CompletionBriefInput,
        ContextDurableRead, ContextScopeRead,
    },
    evidence_cache::{active_cache_for_query_only_tx, ActiveEvidenceCacheContext},
    input_evidence_snapshot::{
        filter_present_scoped_turns_tx, load_scoped_continuity_binding_tx,
        load_scoped_family_records_tx, select_scoped_live_protocol_keys_tx,
        select_scoped_turn_transcript_keys_batch_tx, select_scoped_window_keys_tx,
        ScopedContinuityBinding, ScopedRecordLoadOutcome,
    },
    task_result_settlement::TaskResultSettlementRecord,
};

const MAX_PROTOCOL_LINEAGE_STEPS: usize = 64;

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub(crate) enum ScopedEvidenceReadError {
    #[error("scoped evidence read retired or disallowed lifecycle posture for {}#{}", scope.agent_id, scope.identity_incarnation)]
    RetiredScope { scope: InputEvidenceScope },
    #[error("scoped evidence read control_revision mismatch for {}#{}: expected={expected}, actual={actual:?}", scope.agent_id, scope.identity_incarnation)]
    ControlRevisionMismatch {
        scope: InputEvidenceScope,
        expected: u64,
        actual: Option<u64>,
    },
    #[error("scoped evidence read Work publication revision mismatch for {}#{}: expected={expected}, actual={actual:?}", scope.agent_id, scope.identity_incarnation)]
    WorkPublicationMismatch {
        scope: InputEvidenceScope,
        expected: u64,
        actual: Option<u64>,
    },
    #[error("scoped evidence read Task publication revision mismatch for {}#{}: expected={expected}, actual={actual:?}", scope.agent_id, scope.identity_incarnation)]
    TaskPublicationMismatch {
        scope: InputEvidenceScope,
        expected: u64,
        actual: Option<u64>,
    },
    #[error("scoped evidence read Scheduling publication revision mismatch for {}#{}: expected={expected}, actual={actual:?}", scope.agent_id, scope.identity_incarnation)]
    SchedulingPublicationMismatch {
        scope: InputEvidenceScope,
        expected: u64,
        actual: Option<u64>,
    },
    #[error("scoped evidence record {}:{} is unqualified or belongs to another incarnation of {}#{}", key.family.as_str(), key.id, scope.agent_id, scope.identity_incarnation)]
    UnqualifiedRecord { scope: InputEvidenceScope, key: Key },
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
#[error(
    "agent {}#{} entered deletion or retired before preview delivery (status={status:?}, deleting_in_progress={deleting_in_progress})",
    scope.agent_id,
    scope.identity_incarnation
)]
pub(crate) struct PreviewAgentDeletingOrRetiredError {
    pub scope: InputEvidenceScope,
    pub status: Option<AgentRegistryStatus>,
    pub deleting_in_progress: bool,
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
#[error(
    "turn content or input evidence for {}#{} was deleted or pruned before provider dispatch",
    scope.agent_id,
    scope.identity_incarnation
)]
pub(crate) struct PromptInvalidatedBeforeProviderDispatchError {
    pub scope: InputEvidenceScope,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PreviewDeletionVerdict {
    Valid,
    AgentDeletingOrRetired {
        status: Option<AgentRegistryStatus>,
        deleting_in_progress: bool,
    },
    TurnOrEvidenceDeletedConcurrently,
}

pub(crate) const TURN_CONTENT_DELETION_SEQUENCE_DOMAIN: &str = "turn_content_deletion";

/// Serializes prompt `Preview` and irrevocable provider dispatch against
/// concurrent whole-agent deletion, turn-content deletion
/// (`delete_turn_content`), and evidence retention prunes.
///
/// Cache eviction alone cannot invalidate an already-captured `ContextSnapshot`
/// or rendered `EffectivePrompt` held in local variables (`#6049`, Stages 3 & 6).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PreviewDeletionFence {
    scope: InputEvidenceScope,
    deleted_turn_watermark: u64,
    prune_tombstone_count: u64,
    max_prune_revision: u64,
}

impl PreviewDeletionFence {
    pub(crate) fn observe_tx(tx: &Transaction<'_>, scope: &InputEvidenceScope) -> Result<Self> {
        let (status, matches_incarnation, deleting_in_progress) =
            inspect_preview_identity_liveness_tx(tx, scope)?;
        if deleting_in_progress
            || !matches_incarnation
            || status != Some(AgentRegistryStatus::Active)
        {
            return Err(PreviewAgentDeletingOrRetiredError {
                scope: scope.clone(),
                status,
                deleting_in_progress,
            }
            .into());
        }
        let deleted_turn_watermark = deleted_turn_watermark_tx(tx, scope)?;
        let (prune_tombstone_count, max_prune_revision) = prune_tombstone_watermark_tx(tx, scope)?;
        Ok(Self {
            scope: scope.clone(),
            deleted_turn_watermark,
            prune_tombstone_count,
            max_prune_revision,
        })
    }

    pub(crate) fn scope(&self) -> &InputEvidenceScope {
        &self.scope
    }

    pub(crate) fn verify_before_return(
        &self,
        db: &super::RuntimeDb,
        use_preparation_pool: bool,
    ) -> Result<PreviewDeletionVerdict> {
        let check = |tx: &Transaction<'_>| self.verify_tx(tx);
        if use_preparation_pool {
            db.read_for_preparation_labelled("context.preview_deletion_fence", check)
        } else {
            db.with_read(|connection| {
                let tx = connection
                    .transaction_with_behavior(rusqlite::TransactionBehavior::Deferred)?;
                let verdict = check(&tx)?;
                tx.commit()?;
                Ok(verdict)
            })
        }
    }

    fn verify_tx(&self, tx: &Transaction<'_>) -> Result<PreviewDeletionVerdict> {
        let (status, matches_incarnation, deleting_in_progress) =
            inspect_preview_identity_liveness_tx(tx, &self.scope)?;
        if deleting_in_progress
            || !matches_incarnation
            || status != Some(AgentRegistryStatus::Active)
        {
            return Ok(PreviewDeletionVerdict::AgentDeletingOrRetired {
                status,
                deleting_in_progress,
            });
        }
        let deleted_turn_watermark = deleted_turn_watermark_tx(tx, &self.scope)?;
        let (prune_tombstone_count, max_prune_revision) =
            prune_tombstone_watermark_tx(tx, &self.scope)?;
        if deleted_turn_watermark != self.deleted_turn_watermark
            || prune_tombstone_count != self.prune_tombstone_count
            || max_prune_revision != self.max_prune_revision
        {
            return Ok(PreviewDeletionVerdict::TurnOrEvidenceDeletedConcurrently);
        }
        Ok(PreviewDeletionVerdict::Valid)
    }
}

fn inspect_preview_identity_liveness_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
) -> Result<(Option<AgentRegistryStatus>, bool, bool)> {
    let payload: Option<String> = tx
        .query_row(
            "SELECT payload_json FROM agent_identities WHERE agent_id = ?1",
            [&scope.agent_id],
            |row| row.get(0),
        )
        .optional()?;
    let identity = payload
        .as_deref()
        .map(super::repositories::decode_agent_identity_payload)
        .transpose()?;
    let deleting_in_progress: bool = tx.query_row(
        "SELECT EXISTS(
             SELECT 1 FROM agent_deletion_jobs
             WHERE agent_id = ?1 AND status NOT IN ('completed', 'abandoned')
         )",
        [&scope.agent_id],
        |row| row.get(0),
    )?;
    let matches_incarnation = identity
        .as_ref()
        .is_some_and(|record| record.incarnation == scope.identity_incarnation);
    Ok((
        identity.map(|record| record.status),
        matches_incarnation,
        deleting_in_progress,
    ))
}

fn deleted_turn_watermark_tx(tx: &Transaction<'_>, scope: &InputEvidenceScope) -> Result<u64> {
    let scope_key = holon_storage::sequences::agent_sequence_scope(&scope.agent_id);
    let watermark: i64 = tx.query_row(
        "SELECT COALESCE(
             (SELECT last_value FROM runtime_sequences WHERE domain = ?1 AND scope_key = ?2),
             0
         )",
        params![TURN_CONTENT_DELETION_SEQUENCE_DOMAIN, scope_key],
        |row| row.get(0),
    )?;
    Ok(u64::try_from(watermark)?)
}

fn prune_tombstone_watermark_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
) -> Result<(u64, u64)> {
    let incarnation = i64::try_from(scope.identity_incarnation)?;
    let (count, max_rev): (i64, i64) = tx.query_row(
        "SELECT COUNT(*), COALESCE(MAX(prune_revision), 0)
           FROM input_evidence_prune_tombstones
          WHERE agent_id = ?1 AND identity_incarnation = ?2",
        params![scope.agent_id, incarnation],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    Ok((u64::try_from(count)?, u64::try_from(max_rev)?))
}

/// Controls whether `ContextInputs::history_transcript*` filters to assistant
/// rounds and tool results (loaded context capture) or returns all transcript
/// entry kinds (cold history inspection).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum TranscriptHistoryMode {
    #[default]
    LoadedAssistantAndToolsOnly,
    FullColdWindow,
}

#[derive(Debug, Clone)]
pub(crate) enum TaskRecoveryWorkExecution {
    Present(Arc<QualifiedInputEvidence>),
    Absent,
    Pruned,
}

/// Narrow direct `InputEvidence` slice acquired in one `DEFERRED` cut for
/// `task_result_recovery` without expanding transitive `Turn`, `ToolExecution`,
/// `Transcript`, or `Brief` closures (`#6101`).
#[derive(Debug, Clone, Default)]
pub(crate) struct TaskRecoveryInputs {
    pub(crate) messages: BTreeMap<String, Arc<QualifiedInputEvidence>>,
    pub(crate) execution_initialized: bool,
    pub(crate) open_attempts: BTreeMap<String, Arc<QualifiedInputEvidence>>,
    pub(crate) work_executions: BTreeMap<String, TaskRecoveryWorkExecution>,
}

impl TaskRecoveryInputs {
    pub(crate) fn message(&self, id: &str) -> Result<&MessageEnvelope> {
        match self.messages.get(id).map(|row| &row.record) {
            Some(PreparedInputEvidence::Message(message)) => Ok(message),
            _ => anyhow::bail!("recovery source Message is unavailable: {id}"),
        }
    }

    pub(crate) fn execution_lane_busy(&self) -> Result<bool> {
        for evidence in self.open_attempts.values() {
            ensure!(
                matches!(
                    &evidence.record,
                    PreparedInputEvidence::Attempt(row)
                        if row.state == ExecutionAttemptState::Open
                ),
                "recovery Open Attempt frontier is incomplete"
            );
        }
        Ok(!self.open_attempts.is_empty())
    }

    pub(crate) fn execution_work_item(
        &self,
        id: &str,
    ) -> Result<crate::runtime::resident_input_evidence::ObservedWorkExecution<'_>> {
        use crate::runtime::resident_input_evidence::{
            InputEvidenceReadError, ObservedWorkExecution,
        };
        let key = Key::new(Family::WorkExecution, id);
        match self
            .work_executions
            .get(id)
            .ok_or_else(|| InputEvidenceReadError::NeedsPreparation(key))?
        {
            TaskRecoveryWorkExecution::Present(evidence) => match &evidence.record {
                PreparedInputEvidence::WorkExecution {
                    work_item_id,
                    record,
                } if work_item_id == id => Ok(ObservedWorkExecution::Present(record)),
                _ => anyhow::bail!("execution Work key differs from qualified body"),
            },
            TaskRecoveryWorkExecution::Absent => Ok(ObservedWorkExecution::Absent),
            TaskRecoveryWorkExecution::Pruned => Ok(ObservedWorkExecution::Pruned),
        }
    }
}

struct AttachedWorkDomain<'a> {
    work: &'a CapturedWork,
    state: &'a AgentState,
    triggers: &'a [ExternalTriggerRecord],
    completion_deliveries: Option<&'a WorkCompletionDeliveries>,
}

/// Single-transaction, incarnation-scoped `InputEvidence` reader backed by
/// [`VersionedEvidenceCache`].
pub(crate) struct CachedScopedEvidenceReader<'a> {
    tx: &'a Transaction<'a>,
    scope: InputEvidenceScope,
    scope_read: &'a ContextScopeRead<'a>,
    liveness: ScopeLiveness,
    binding: ScopedContinuityBinding,
    active_cache: Option<ActiveEvidenceCacheContext>,
    transcript_history_mode: TranscriptHistoryMode,
    attached_work: Option<AttachedWorkDomain<'a>>,
    attached_tasks: Option<&'a CapturedTasks>,
    input_budget: Option<&'a crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger>,
    reference_warning_deduper: Option<&'a crate::context::RecentTurnReferenceWarningDeduper>,
    records_memo: RefCell<BTreeMap<Key, ScopedRecordLoadOutcome>>,
    present_turns_memo: RefCell<BTreeMap<String, bool>>,
}

impl<'a> CachedScopedEvidenceReader<'a> {
    pub(crate) fn new(
        tx: &'a Transaction<'a>,
        scope: InputEvidenceScope,
        scope_read: &'a ContextScopeRead<'a>,
        liveness: ScopeLiveness,
        expected_control_revision: Option<u64>,
    ) -> Result<Self> {
        ensure!(
            !scope.agent_id.is_empty() && scope.identity_incarnation > 0,
            "invalid scoped evidence reader scope"
        );
        scope_read.validate_identity_scope(tx, &scope)?;
        let identity = scope_read.facts().identity.as_ref().ok_or_else(|| {
            ScopedEvidenceReadError::RetiredScope {
                scope: scope.clone(),
            }
        })?;
        let status_allowed = match liveness {
            ScopeLiveness::ActiveOnly => identity.status == AgentRegistryStatus::Active,
            ScopeLiveness::ActiveOrDeletingRecovery => matches!(
                identity.status,
                AgentRegistryStatus::Active | AgentRegistryStatus::Deleting
            ),
        };
        if !status_allowed || identity.incarnation != scope.identity_incarnation {
            return Err(ScopedEvidenceReadError::RetiredScope { scope }.into());
        }
        if let Some(expected) = expected_control_revision {
            let actual = scope_read.facts().control_revision;
            if actual != Some(expected) || scope_read.facts().state.is_none() {
                return Err(ScopedEvidenceReadError::ControlRevisionMismatch {
                    scope,
                    expected,
                    actual,
                }
                .into());
            }
        }
        let binding = load_scoped_continuity_binding_tx(tx, &scope)?;
        let active_cache = active_cache_for_query_only_tx(tx);
        Ok(Self {
            tx,
            scope,
            scope_read,
            liveness,
            binding,
            active_cache,
            transcript_history_mode: TranscriptHistoryMode::LoadedAssistantAndToolsOnly,
            attached_work: None,
            attached_tasks: None,
            input_budget: None,
            reference_warning_deduper: None,
            records_memo: RefCell::new(BTreeMap::new()),
            present_turns_memo: RefCell::new(BTreeMap::new()),
        })
    }

    pub(crate) fn with_input_budget(
        mut self,
        budget: &'a crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger,
    ) -> Self {
        self.input_budget = Some(budget);
        self
    }

    pub(crate) fn input_budget(
        &self,
    ) -> Option<(
        crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger,
        InputEvidenceScope,
    )> {
        self.input_budget
            .map(|budget| (budget.clone(), self.scope.clone()))
    }

    pub(crate) fn with_transcript_history_mode(mut self, mode: TranscriptHistoryMode) -> Self {
        self.transcript_history_mode = mode;
        self
    }

    pub(crate) fn with_reference_warning_deduper(
        mut self,
        deduper: &'a crate::context::RecentTurnReferenceWarningDeduper,
    ) -> Self {
        self.reference_warning_deduper = Some(deduper);
        self
    }

    pub(crate) fn reference_warning_deduper(
        &self,
    ) -> Option<&'a crate::context::RecentTurnReferenceWarningDeduper> {
        self.reference_warning_deduper
    }

    /// Attaches a resident [`CapturedWork`] snapshot after verifying inside
    /// `self.tx` that `work.scope == self.scope` and
    /// `work_domain_current.revision == Some(work.revision)`.
    pub(crate) fn with_captured_work(
        mut self,
        work: &'a CapturedWork,
        state: &'a AgentState,
        triggers: &'a [ExternalTriggerRecord],
        completion_deliveries: Option<&'a WorkCompletionDeliveries>,
    ) -> Result<Self> {
        ensure!(
            work.scope == self.scope
                && state.id == self.scope.agent_id
                && triggers
                    .iter()
                    .all(|trigger| trigger.target_agent_id == state.id),
            "scoped evidence reader Work attachment scope mismatch"
        );
        let actual =
            current_domain_revision_tx(self.tx, "work_domain_current", &self.scope.agent_id)?;
        if actual != Some(work.revision) {
            return Err(ScopedEvidenceReadError::WorkPublicationMismatch {
                scope: self.scope,
                expected: work.revision,
                actual,
            }
            .into());
        }
        self.attached_work = Some(AttachedWorkDomain {
            work,
            state,
            triggers,
            completion_deliveries,
        });
        Ok(self)
    }

    /// Attaches a resident [`CapturedTasks`] snapshot after verifying inside
    /// `self.tx` that `tasks.scope == self.scope` and
    /// `task_domain_current.revision == Some(tasks.coverage.revision)`.
    pub(crate) fn with_captured_tasks(mut self, tasks: &'a CapturedTasks) -> Result<Self> {
        ensure!(
            tasks.scope == self.scope && tasks.revision == tasks.coverage.revision,
            "scoped evidence reader Task attachment scope mismatch"
        );
        let actual =
            current_domain_revision_tx(self.tx, "task_domain_current", &self.scope.agent_id)?;
        if actual != Some(tasks.coverage.revision) {
            return Err(ScopedEvidenceReadError::TaskPublicationMismatch {
                scope: self.scope,
                expected: tasks.coverage.revision,
                actual,
            }
            .into());
        }
        self.attached_tasks = Some(tasks);
        Ok(self)
    }

    /// Verifies inside `self.tx` that `work_scope == self.scope` and
    /// `work_domain_current` has `revision == Some(expected_revision)`.
    pub(crate) fn with_work_revision(
        self,
        work_scope: &InputEvidenceScope,
        expected_revision: u64,
    ) -> Result<Self> {
        ensure!(
            work_scope == &self.scope,
            "scoped evidence reader Work attachment scope mismatch"
        );
        let actual =
            current_domain_revision_tx(self.tx, "work_domain_current", &self.scope.agent_id)?;
        if actual != Some(expected_revision) {
            return Err(ScopedEvidenceReadError::WorkPublicationMismatch {
                scope: self.scope,
                expected: expected_revision,
                actual,
            }
            .into());
        }
        Ok(self)
    }

    /// Verifies inside `self.tx` that `task_scope == self.scope` and
    /// `task_domain_current` has `revision == Some(expected_revision)`.
    pub(crate) fn with_task_revision(
        self,
        task_scope: &InputEvidenceScope,
        expected_revision: u64,
    ) -> Result<Self> {
        ensure!(
            task_scope == &self.scope,
            "scoped evidence reader Task attachment scope mismatch"
        );
        let actual =
            current_domain_revision_tx(self.tx, "task_domain_current", &self.scope.agent_id)?;
        if actual != Some(expected_revision) {
            return Err(ScopedEvidenceReadError::TaskPublicationMismatch {
                scope: self.scope,
                expected: expected_revision,
                actual,
            }
            .into());
        }
        Ok(self)
    }

    /// Verifies inside `self.tx` that `scheduling_scope == self.scope` and
    /// `scheduling_domain_current` has `revision == Some(expected_revision)`.
    pub(crate) fn with_scheduling_revision(
        self,
        scheduling_scope: &InputEvidenceScope,
        expected_revision: u64,
    ) -> Result<Self> {
        ensure!(
            scheduling_scope == &self.scope,
            "scoped evidence reader Scheduling attachment scope mismatch"
        );
        let actual =
            current_domain_revision_tx(self.tx, "scheduling_domain_current", &self.scope.agent_id)?;
        if actual != Some(expected_revision) {
            return Err(ScopedEvidenceReadError::SchedulingPublicationMismatch {
                scope: self.scope,
                expected: expected_revision,
                actual,
            }
            .into());
        }
        Ok(self)
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn scope(&self) -> &InputEvidenceScope {
        &self.scope
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn scope_read(&self) -> &ContextScopeRead<'a> {
        self.scope_read
    }

    pub(crate) fn transcript_history_mode(&self) -> TranscriptHistoryMode {
        self.transcript_history_mode
    }

    pub(crate) fn check_agent_scope(&self, agent_id: &str) -> Result<()> {
        ensure!(
            agent_id == self.scope.agent_id,
            "scoped evidence reader agent mismatch: expected={}, actual={agent_id}",
            self.scope.agent_id
        );
        Ok(())
    }

    fn ensure_loaded_batch(&self, family: Family, ids: &[String]) -> Result<()> {
        let missing: Vec<String> = {
            let memo = self.records_memo.borrow();
            let mut seen = BTreeSet::new();
            ids.iter()
                .filter(|id| {
                    seen.insert(id.as_str()) && !memo.contains_key(&Key::new(family, id.as_str()))
                })
                .cloned()
                .collect()
        };
        if missing.is_empty() {
            return Ok(());
        }
        let loaded = load_scoped_family_records_tx(
            self.tx,
            &self.scope,
            &self.binding,
            family,
            &missing,
            self.active_cache.as_ref(),
        )?;
        let mut memo = self.records_memo.borrow_mut();
        for (id, outcome) in loaded {
            memo.insert(Key::new(family, id), outcome);
        }
        Ok(())
    }

    fn outcome_for_key(&self, key: &Key) -> Result<ScopedRecordLoadOutcome> {
        if let Some(existing) = self.records_memo.borrow().get(key).cloned() {
            return Ok(existing);
        }
        self.ensure_loaded_batch(key.family, std::slice::from_ref(&key.id))?;
        Ok(self
            .records_memo
            .borrow()
            .get(key)
            .cloned()
            .unwrap_or(ScopedRecordLoadOutcome::Missing))
    }

    /// Loads one scoped `QualifiedInputEvidence` record by key:
    /// - Returns `Ok(Some(Arc<QualifiedInputEvidence>))` when live and owned by `self.scope`;
    /// - Returns `Ok(None)` when absent or pruned via `input_evidence_prune_tombstones`;
    /// - Returns `Err(ScopedEvidenceReadError::UnqualifiedRecord)` when a row
    ///   exists under `agent_id` in another `identity_incarnation` or with `NULL`
    ///   `input_evidence_revision`.
    pub(crate) fn qualified_by_key(
        &self,
        key: &Key,
    ) -> Result<Option<Arc<QualifiedInputEvidence>>> {
        match self.outcome_for_key(key)? {
            ScopedRecordLoadOutcome::Qualified { evidence, .. } => {
                ensure!(
                    evidence.locator.scope == self.scope && evidence.locator.key == *key,
                    "scoped evidence locator mismatch"
                );
                Ok(Some(evidence))
            }
            ScopedRecordLoadOutcome::Tombstoned | ScopedRecordLoadOutcome::Missing => Ok(None),
            ScopedRecordLoadOutcome::UnqualifiedScopeOrNullRevision => {
                Err(ScopedEvidenceReadError::UnqualifiedRecord {
                    scope: self.scope.clone(),
                    key: key.clone(),
                }
                .into())
            }
        }
    }

    pub(crate) fn qualified_by_id_checked(
        &self,
        family: Family,
        id: &str,
    ) -> Result<Option<Arc<QualifiedInputEvidence>>> {
        self.qualified_by_key(&Key::new(family, id))
    }

    pub(crate) fn is_tombstoned(&self, key: &Key) -> Result<bool> {
        Ok(matches!(
            self.outcome_for_key(key)?,
            ScopedRecordLoadOutcome::Tombstoned
        ))
    }

    /// Acquires the narrow direct `InputEvidence` facts required by
    /// `task_result_recovery` (`Message` bodies for due/queued/bound roots,
    /// `current_execution_binding` direct roots, `execution_protocol_partitions`
    /// initialization, scoped `Open` `Attempt`s, and requested `WorkExecution`
    /// observations) inside `self.tx` without expanding transitive `Turn`,
    /// `ToolExecution`, `Transcript`, or `Brief` closures (`#6101`).
    pub(crate) fn load_task_recovery_inputs(
        &self,
        required_roots: &BTreeSet<Key>,
        include_live_execution_roots: bool,
        record_limit: usize,
        byte_limit: usize,
    ) -> Result<TaskRecoveryInputs> {
        use super::input_evidence_snapshot::InputEvidenceSnapshotError;

        let mut message_ids = BTreeSet::new();
        let mut turn_ids = BTreeSet::new();
        let mut attempt_ids = BTreeSet::new();
        let mut work_ids = BTreeSet::new();
        for key in required_roots {
            match key.family {
                Family::Message => {
                    message_ids.insert(key.id.clone());
                }
                Family::Turn => {
                    turn_ids.insert(key.id.clone());
                }
                Family::Attempt => {
                    attempt_ids.insert(key.id.clone());
                }
                Family::WorkExecution => {
                    work_ids.insert(key.id.clone());
                }
                other => {
                    anyhow::bail!(
                        "task recovery narrow input reader does not accept root family {}",
                        other.as_str()
                    );
                }
            }
        }

        let mut execution_initialized = false;
        let mut open_attempt_ids = BTreeSet::new();
        if include_live_execution_roots {
            execution_initialized = self.tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM execution_protocol_partitions WHERE agent_id=?1)",
                [&self.scope.agent_id],
                |row| row.get(0),
            )?;
            for key in select_scoped_live_protocol_keys_tx(self.tx, &self.scope, &self.binding)? {
                match key.family {
                    Family::Attempt => {
                        open_attempt_ids.insert(key.id.clone());
                        attempt_ids.insert(key.id);
                    }
                    Family::WorkExecution => {
                        work_ids.insert(key.id);
                    }
                    _ => unreachable!("live protocol keys only select Attempt and WorkExecution"),
                }
            }
            ensure!(
                open_attempt_ids.len() <= 1,
                "multiple qualified Open attempts"
            );
        }

        let mut loaded_records = 0usize;
        let mut loaded_bytes = 0usize;
        let mut account_record = |evidence: &QualifiedInputEvidence| -> Result<()> {
            loaded_records = loaded_records.saturating_add(1);
            if loaded_records > record_limit {
                return Err(InputEvidenceSnapshotError::ResourceExhausted(
                    "input evidence record limit",
                )
                .into());
            }
            loaded_bytes = loaded_bytes.saturating_add(evidence.resident_bytes);
            if loaded_bytes > byte_limit {
                return Err(InputEvidenceSnapshotError::ResourceExhausted(
                    "input evidence byte limit",
                )
                .into());
            }
            Ok(())
        };

        let message_vec: Vec<String> = message_ids.iter().cloned().collect();
        self.ensure_loaded_batch(Family::Message, &message_vec)?;
        let mut messages = BTreeMap::new();
        for id in &message_vec {
            let key = Key::new(Family::Message, id);
            match self.outcome_for_key(&key)? {
                ScopedRecordLoadOutcome::Qualified { evidence, .. } => {
                    ensure!(
                        evidence.locator.scope == self.scope && evidence.locator.key == key,
                        "scoped evidence locator mismatch"
                    );
                    let PreparedInputEvidence::Message(message) = &evidence.record else {
                        anyhow::bail!("scoped Message record family mismatch for {id}");
                    };
                    if include_live_execution_roots {
                        if let Some(work_id) = message.work_item_id.as_ref() {
                            ensure!(
                                work_id.len() <= 4096,
                                "execution Work ID exceeds metadata bound"
                            );
                            work_ids.insert(work_id.clone());
                        }
                    }
                    account_record(&evidence)?;
                    messages.insert(id.clone(), evidence);
                }
                ScopedRecordLoadOutcome::Tombstoned => {}
                ScopedRecordLoadOutcome::Missing => {
                    return Err(InputEvidenceSnapshotError::needs_preparation(
                        &self.scope,
                        format!(
                            "{}:{} unavailable without tombstone",
                            key.family.as_str(),
                            key.id
                        ),
                    )
                    .into());
                }
                ScopedRecordLoadOutcome::UnqualifiedScopeOrNullRevision => {
                    return Err(ScopedEvidenceReadError::UnqualifiedRecord {
                        scope: self.scope.clone(),
                        key,
                    }
                    .into());
                }
            }
        }

        let turn_vec: Vec<String> = turn_ids.into_iter().collect();
        self.ensure_loaded_batch(Family::Turn, &turn_vec)?;
        for id in &turn_vec {
            let key = Key::new(Family::Turn, id);
            match self.outcome_for_key(&key)? {
                ScopedRecordLoadOutcome::Qualified { evidence, .. } => {
                    ensure!(
                        evidence.locator.scope == self.scope && evidence.locator.key == key,
                        "scoped evidence locator mismatch"
                    );
                    account_record(&evidence)?;
                }
                ScopedRecordLoadOutcome::Tombstoned => {}
                ScopedRecordLoadOutcome::Missing => {
                    return Err(InputEvidenceSnapshotError::needs_preparation(
                        &self.scope,
                        format!(
                            "{}:{} unavailable without tombstone",
                            key.family.as_str(),
                            key.id
                        ),
                    )
                    .into());
                }
                ScopedRecordLoadOutcome::UnqualifiedScopeOrNullRevision => {
                    return Err(ScopedEvidenceReadError::UnqualifiedRecord {
                        scope: self.scope.clone(),
                        key,
                    }
                    .into());
                }
            }
        }

        let attempt_vec: Vec<String> = attempt_ids.into_iter().collect();
        self.ensure_loaded_batch(Family::Attempt, &attempt_vec)?;
        let mut open_attempts = BTreeMap::new();
        for id in &attempt_vec {
            let key = Key::new(Family::Attempt, id);
            match self.outcome_for_key(&key)? {
                ScopedRecordLoadOutcome::Qualified { evidence, .. } => {
                    ensure!(
                        evidence.locator.scope == self.scope && evidence.locator.key == key,
                        "scoped evidence locator mismatch"
                    );
                    account_record(&evidence)?;
                    if open_attempt_ids.contains(id) {
                        open_attempts.insert(id.clone(), evidence);
                    }
                }
                ScopedRecordLoadOutcome::Tombstoned => {}
                ScopedRecordLoadOutcome::Missing => {
                    return Err(InputEvidenceSnapshotError::needs_preparation(
                        &self.scope,
                        format!(
                            "{}:{} unavailable without tombstone",
                            key.family.as_str(),
                            key.id
                        ),
                    )
                    .into());
                }
                ScopedRecordLoadOutcome::UnqualifiedScopeOrNullRevision => {
                    return Err(ScopedEvidenceReadError::UnqualifiedRecord {
                        scope: self.scope.clone(),
                        key,
                    }
                    .into());
                }
            }
        }
        for id in &open_attempt_ids {
            ensure!(
                open_attempts.get(id).is_some_and(|evidence| matches!(
                    &evidence.record,
                    PreparedInputEvidence::Attempt(attempt)
                        if attempt.state == ExecutionAttemptState::Open
                )),
                "recovery Open Attempt frontier is incomplete"
            );
        }

        let work_vec: Vec<String> = work_ids.into_iter().collect();
        for id in &work_vec {
            ensure!(id.len() <= 4096, "execution Work ID exceeds metadata bound");
        }
        self.ensure_loaded_batch(Family::WorkExecution, &work_vec)?;
        let mut work_executions = BTreeMap::new();
        for id in work_vec {
            let key = Key::new(Family::WorkExecution, &id);
            let obs = match self.outcome_for_key(&key)? {
                ScopedRecordLoadOutcome::Qualified { evidence, .. } => {
                    ensure!(
                        evidence.locator.scope == self.scope && evidence.locator.key == key,
                        "scoped evidence locator mismatch"
                    );
                    account_record(&evidence)?;
                    TaskRecoveryWorkExecution::Present(evidence)
                }
                ScopedRecordLoadOutcome::Tombstoned => TaskRecoveryWorkExecution::Pruned,
                ScopedRecordLoadOutcome::Missing => TaskRecoveryWorkExecution::Absent,
                ScopedRecordLoadOutcome::UnqualifiedScopeOrNullRevision => {
                    return Err(ScopedEvidenceReadError::UnqualifiedRecord {
                        scope: self.scope.clone(),
                        key,
                    }
                    .into());
                }
            };
            work_executions.insert(id, obs);
        }

        Ok(TaskRecoveryInputs {
            messages,
            execution_initialized,
            open_attempts,
            work_executions,
        })
    }

    /// Batch-loads `ids` of `family`, returning present qualified records keyed by ID.
    /// Errors if any requested ID resolves to a foreign incarnation or `NULL` revision.
    pub(crate) fn qualified_batch(
        &self,
        family: Family,
        ids: &[String],
    ) -> Result<BTreeMap<String, Arc<QualifiedInputEvidence>>> {
        self.ensure_loaded_batch(family, ids)?;
        let memo = self.records_memo.borrow();
        let mut out = BTreeMap::new();
        for id in ids {
            let key = Key::new(family, id);
            match memo.get(&key) {
                Some(ScopedRecordLoadOutcome::Qualified { evidence, .. }) => {
                    ensure!(
                        evidence.locator.scope == self.scope && evidence.locator.key == key,
                        "scoped evidence locator mismatch"
                    );
                    out.insert(id.clone(), Arc::clone(evidence));
                }
                Some(ScopedRecordLoadOutcome::Tombstoned | ScopedRecordLoadOutcome::Missing)
                | None => {}
                Some(ScopedRecordLoadOutcome::UnqualifiedScopeOrNullRevision) => {
                    return Err(ScopedEvidenceReadError::UnqualifiedRecord {
                        scope: self.scope.clone(),
                        key,
                    }
                    .into());
                }
            }
        }
        Ok(out)
    }

    /// Evaluates one scoped window selector (`ORDER BY ... DESC LIMIT limit`),
    /// batch-loads the selected keys through `VersionedEvidenceCache`, and returns
    /// them in canonical chronological order (oldest -> newest among the newest `limit`).
    pub(crate) fn qualified_window(
        &self,
        selector: &InputWindowSelector,
        limit: usize,
    ) -> Result<Vec<Arc<QualifiedInputEvidence>>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        if let InputWindowSelector::OwnerTurns {
            owner: TurnOwner::AgentLifecycle { agent_id },
        } = selector
        {
            self.check_agent_scope(agent_id)?;
        }
        let keys =
            select_scoped_window_keys_tx(self.tx, &self.scope, &self.binding, selector, limit)?;
        if keys.is_empty() {
            return Ok(Vec::new());
        }
        let family = keys[0].family;
        let ids: Vec<String> = keys.iter().map(|key| key.id.clone()).collect();
        let loaded = self.qualified_batch(family, &ids)?;
        let mut ordered = Vec::with_capacity(keys.len());
        for key in keys {
            let evidence = loaded.get(&key.id).cloned().ok_or_else(|| {
                anyhow::anyhow!(
                    "selected window member {}:{} disappeared inside transaction",
                    key.family.as_str(),
                    key.id
                )
            })?;
            ordered.push(evidence);
        }
        ordered.reverse();
        Ok(ordered)
    }

    /// Batched `turn_id IN (...)` transcript loader scoped to `(agent_id, identity_incarnation)`
    /// and excluding `input_evidence_prune_tombstones`, sorted identically to
    /// `CapturedInputEvidence::transcripts_for_turns`.
    pub(crate) fn qualified_transcripts_for_turns(
        &self,
        turn_ids: &[String],
    ) -> Result<Vec<Arc<QualifiedInputEvidence>>> {
        if turn_ids.is_empty() {
            return Ok(Vec::new());
        }
        // Reject foreign-incarnation / null-revision Turn IDs while allowing
        // pruned or absent Turn IDs to yield empty transcript sets.
        self.ensure_loaded_batch(Family::Turn, turn_ids)?;
        {
            let memo = self.records_memo.borrow();
            for turn_id in turn_ids {
                let key = Key::new(Family::Turn, turn_id);
                if matches!(
                    memo.get(&key),
                    Some(ScopedRecordLoadOutcome::UnqualifiedScopeOrNullRevision)
                ) {
                    return Err(ScopedEvidenceReadError::UnqualifiedRecord {
                        scope: self.scope.clone(),
                        key,
                    }
                    .into());
                }
            }
        }
        let by_turn = select_scoped_turn_transcript_keys_batch_tx(self.tx, &self.scope, turn_ids)?;
        let mut transcript_ids = BTreeSet::new();
        for keys in by_turn.values() {
            for key in keys {
                transcript_ids.insert(key.id.clone());
            }
        }
        if transcript_ids.is_empty() {
            return Ok(Vec::new());
        }
        let id_vec: Vec<String> = transcript_ids.into_iter().collect();
        let loaded = self.qualified_batch(Family::Transcript, &id_vec)?;
        let mut entries: Vec<Arc<QualifiedInputEvidence>> = loaded.into_values().collect();
        entries.sort_by(|left, right| {
            left.order_sequence
                .unwrap_or(u64::MAX)
                .cmp(&right.order_sequence.unwrap_or(u64::MAX))
                .then_with(|| left.created_at.cmp(&right.created_at))
                .then_with(|| left.locator.key.id.cmp(&right.locator.key.id))
        });
        Ok(entries)
    }

    fn ensure_present_turns_checked(&self, turn_ids: &BTreeSet<String>) -> Result<()> {
        let unchecked: BTreeSet<String> = {
            let memo = self.present_turns_memo.borrow();
            turn_ids
                .iter()
                .filter(|id| !memo.contains_key(id.as_str()))
                .cloned()
                .collect()
        };
        if unchecked.is_empty() {
            return Ok(());
        }
        let present = filter_present_scoped_turns_tx(self.tx, &self.scope, &unchecked)?;
        let mut memo = self.present_turns_memo.borrow_mut();
        for id in unchecked {
            let is_present = present.contains(&id);
            memo.insert(id, is_present);
        }
        Ok(())
    }

    /// Resolves canonical `conversation_input_assignments` for `message_ids` in
    /// `self.scope`, filtering out assignments whose target `Turn` is unborn,
    /// pruned, or owned by another incarnation.
    pub(crate) fn message_turn_assignments(
        &self,
        message_ids: &BTreeSet<String>,
    ) -> Result<BTreeMap<String, Option<String>>> {
        if message_ids.is_empty() {
            return Ok(BTreeMap::new());
        }
        let id_vec: Vec<String> = message_ids.iter().cloned().collect();
        self.ensure_loaded_batch(Family::Message, &id_vec)?;
        let mut candidate_turns = BTreeSet::new();
        let mut raw_assignments: Vec<(String, Option<String>, bool)> =
            Vec::with_capacity(id_vec.len());
        {
            let memo = self.records_memo.borrow();
            for id in &id_vec {
                let key = Key::new(Family::Message, id);
                match memo.get(&key) {
                    Some(ScopedRecordLoadOutcome::Qualified {
                        evidence,
                        live_message_turn_id,
                    }) => {
                        ensure!(
                            evidence.locator.scope == self.scope
                                && matches!(&evidence.record, PreparedInputEvidence::Message(msg)
                                    if msg.agent_id == self.scope.agent_id && msg.id == *id),
                            "scoped Message assignment scope/family mismatch"
                        );
                        if let Some(turn_id) = live_message_turn_id {
                            candidate_turns.insert(turn_id.clone());
                        }
                        raw_assignments.push((id.clone(), live_message_turn_id.clone(), true));
                    }
                    Some(
                        ScopedRecordLoadOutcome::Tombstoned | ScopedRecordLoadOutcome::Missing,
                    )
                    | None => {
                        raw_assignments.push((id.clone(), None, false));
                    }
                    Some(ScopedRecordLoadOutcome::UnqualifiedScopeOrNullRevision) => {
                        return Err(ScopedEvidenceReadError::UnqualifiedRecord {
                            scope: self.scope.clone(),
                            key,
                        }
                        .into());
                    }
                }
            }
        }
        self.ensure_present_turns_checked(&candidate_turns)?;
        let present_turns = self.present_turns_memo.borrow();
        let mut result = BTreeMap::new();
        for (msg_id, turn_opt, msg_present) in raw_assignments {
            let resolved = if msg_present {
                turn_opt.filter(|turn_id| present_turns.get(turn_id).copied().unwrap_or(false))
            } else {
                None
            };
            result.insert(msg_id, resolved);
        }
        Ok(result)
    }

    pub(crate) fn assigned_turn_for_message(&self, id: &str) -> Result<Option<String>> {
        let ids = BTreeSet::from([id.to_owned()]);
        Ok(self.message_turn_assignments(&ids)?.remove(id).flatten())
    }

    pub(crate) fn anchor_messages(&self) -> Result<Vec<MessageEnvelope>> {
        self.qualified_window(&InputWindowSelector::TrustedOperator, 1)?
            .into_iter()
            .map(|evidence| match &evidence.record {
                PreparedInputEvidence::Message(msg) => Ok(msg.clone()),
                _ => anyhow::bail!("scoped TrustedOperator window record family mismatch"),
            })
            .collect()
    }

    pub(crate) fn message_by_id(&self, id: &str) -> Result<Option<MessageEnvelope>> {
        self.qualified_by_key(&Key::new(Family::Message, id))?
            .map(|evidence| match &evidence.record {
                PreparedInputEvidence::Message(msg) => Ok(msg.clone()),
                _ => anyhow::bail!("scoped Message family mismatch"),
            })
            .transpose()
    }

    pub(crate) fn message_exists(&self, id: &str) -> Result<bool> {
        Ok(self
            .qualified_by_key(&Key::new(Family::Message, id))?
            .is_some())
    }

    pub(crate) fn briefs(&self, limit: usize) -> Result<Vec<BriefRecord>> {
        self.qualified_window(&InputWindowSelector::RecentBriefs, limit)?
            .into_iter()
            .map(|evidence| match &evidence.record {
                PreparedInputEvidence::Brief(brief) => Ok(brief.clone()),
                _ => anyhow::bail!("scoped RecentBriefs window record family mismatch"),
            })
            .collect()
    }

    pub(crate) fn brief_by_id(&self, id: &str) -> Result<Option<BriefRecord>> {
        self.qualified_by_key(&Key::new(Family::Brief, id))?
            .map(|evidence| match &evidence.record {
                PreparedInputEvidence::Brief(brief) => Ok(brief.clone()),
                _ => anyhow::bail!("scoped Brief family mismatch"),
            })
            .transpose()
    }

    pub(crate) fn tools(&self, limit: usize) -> Result<Vec<ToolContextProjection>> {
        self.qualified_window(&InputWindowSelector::RecentTools, limit)?
            .into_iter()
            .map(|evidence| match &evidence.record {
                PreparedInputEvidence::ToolExecution(tool) => Ok(tool.clone()),
                _ => anyhow::bail!("scoped RecentTools window record family mismatch"),
            })
            .collect()
    }

    pub(crate) fn tool_by_id(&self, id: &str) -> Result<Option<ToolContextProjection>> {
        self.qualified_by_key(&Key::new(Family::ToolExecution, id))?
            .map(|evidence| match &evidence.record {
                PreparedInputEvidence::ToolExecution(tool) => Ok(tool.clone()),
                _ => anyhow::bail!("scoped ToolExecution family mismatch"),
            })
            .transpose()
    }

    pub(crate) fn turns(&self, limit: usize) -> Result<Vec<TurnRecord>> {
        self.qualified_window(&InputWindowSelector::GlobalTurns, limit)?
            .into_iter()
            .map(|evidence| match &evidence.record {
                PreparedInputEvidence::Turn(turn) => Ok(turn.clone()),
                _ => anyhow::bail!("scoped GlobalTurns window record family mismatch"),
            })
            .collect()
    }

    pub(crate) fn turns_for_owner(
        &self,
        owner: &TurnOwner,
        limit: usize,
    ) -> Result<Vec<TurnRecord>> {
        self.qualified_window(
            &InputWindowSelector::OwnerTurns {
                owner: owner.clone(),
            },
            limit,
        )?
        .into_iter()
        .map(|evidence| match &evidence.record {
            PreparedInputEvidence::Turn(turn) => Ok(turn.clone()),
            _ => anyhow::bail!("scoped OwnerTurns window record family mismatch"),
        })
        .collect()
    }

    pub(crate) fn turn_by_id(&self, id: &str) -> Result<Option<TurnRecord>> {
        self.qualified_by_key(&Key::new(Family::Turn, id))?
            .map(|evidence| match &evidence.record {
                PreparedInputEvidence::Turn(turn) => Ok(turn.clone()),
                _ => anyhow::bail!("scoped Turn family mismatch"),
            })
            .transpose()
    }

    pub(crate) fn transcript(&self, limit: usize) -> Result<Vec<TranscriptEntry>> {
        self.qualified_window(&InputWindowSelector::RecentTranscript, limit)?
            .into_iter()
            .map(|evidence| match &evidence.record {
                PreparedInputEvidence::Transcript(entry) => Ok(entry.clone()),
                _ => anyhow::bail!("scoped RecentTranscript window record family mismatch"),
            })
            .collect()
    }

    pub(crate) fn transcript_for_turns(&self, ids: &[String]) -> Result<Vec<TranscriptEntry>> {
        self.qualified_transcripts_for_turns(ids)?
            .into_iter()
            .map(|evidence| match &evidence.record {
                PreparedInputEvidence::Transcript(entry) => Ok(entry.clone()),
                _ => anyhow::bail!("scoped turn Transcript family mismatch"),
            })
            .collect()
    }

    pub(crate) fn transcript_by_id(&self, id: &str) -> Result<Option<TranscriptEntry>> {
        self.qualified_by_key(&Key::new(Family::Transcript, id))?
            .map(|evidence| match &evidence.record {
                PreparedInputEvidence::Transcript(entry) => Ok(entry.clone()),
                _ => anyhow::bail!("scoped Transcript family mismatch"),
            })
            .transpose()
    }

    pub(crate) fn execution_attempt_by_id(
        &self,
        agent_id: &str,
        id: &str,
    ) -> Result<Option<ExecutionAttempt>> {
        self.check_agent_scope(agent_id)?;
        self.qualified_by_key(&Key::new(Family::Attempt, id))?
            .map(|evidence| match &evidence.record {
                PreparedInputEvidence::Attempt(attempt) => Ok(attempt.clone()),
                _ => anyhow::bail!("scoped Attempt family mismatch"),
            })
            .transpose()
    }

    pub(crate) fn current_input_projection(
        &self,
        agent_id: &str,
        message_id: &str,
    ) -> Result<Option<IdleInputBatchItem>> {
        self.check_agent_scope(agent_id)?;
        let live_keys = select_scoped_live_protocol_keys_tx(self.tx, &self.scope, &self.binding)?;
        let attempt_ids: Vec<String> = live_keys
            .into_iter()
            .filter(|key| key.family == Family::Attempt)
            .map(|key| key.id)
            .collect();
        let attempts = self.qualified_batch(Family::Attempt, &attempt_ids)?;
        for evidence in attempts.values() {
            let PreparedInputEvidence::Attempt(attempt) = &evidence.record else {
                continue;
            };
            if attempt.state == ExecutionAttemptState::Open
                && attempt.source_message_id.as_deref() == Some(message_id)
            {
                return Ok(attempt.input_projection.clone());
            }
        }
        Ok(None)
    }

    pub(crate) fn execution_protocol_state(
        &self,
        agent_id: &str,
    ) -> Result<Option<ExecutionProtocolState>> {
        self.check_agent_scope(agent_id)?;
        let initialized: bool = self.tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM execution_protocol_partitions WHERE agent_id=?1)",
            [&self.scope.agent_id],
            |row| row.get(0),
        )?;
        if !initialized {
            return Ok(None);
        }
        let live_keys = select_scoped_live_protocol_keys_tx(self.tx, &self.scope, &self.binding)?;
        let mut attempt_ids = Vec::new();
        let mut work_ids = Vec::new();
        for key in live_keys {
            match key.family {
                Family::Attempt => attempt_ids.push(key.id),
                Family::WorkExecution => work_ids.push(key.id),
                _ => {}
            }
        }
        let mut state = ExecutionProtocolState::empty(&self.scope.agent_id);
        for (_, evidence) in self.qualified_batch(Family::WorkExecution, &work_ids)? {
            if let PreparedInputEvidence::WorkExecution {
                work_item_id,
                record,
            } = &evidence.record
            {
                state
                    .work_items
                    .insert(work_item_id.clone(), record.clone());
            }
        }
        let mut pending_attempts = attempt_ids;
        let mut seen_attempts = BTreeSet::new();
        let mut outcome_ids = BTreeSet::new();
        let mut steps = 0usize;
        while !pending_attempts.is_empty() && steps < MAX_PROTOCOL_LINEAGE_STEPS {
            steps += 1;
            let batch: Vec<String> = std::mem::take(&mut pending_attempts)
                .into_iter()
                .filter(|id| seen_attempts.insert(id.clone()))
                .collect();
            if batch.is_empty() {
                break;
            }
            for (_, evidence) in self.qualified_batch(Family::Attempt, &batch)? {
                let PreparedInputEvidence::Attempt(attempt) = &evidence.record else {
                    continue;
                };
                if let Some(outcome_id) = attempt.terminal_outcome_id.as_ref() {
                    outcome_ids.insert(outcome_id.clone());
                }
                if let Some(parent_id) = attempt.recovery_of_attempt_id.as_ref() {
                    if !seen_attempts.contains(parent_id) {
                        pending_attempts.push(parent_id.clone());
                    }
                }
                if let Some(work_item_id) = attempt.binding.work_item_id() {
                    if !state.work_items.contains_key(work_item_id) {
                        if let Some(work_ev) =
                            self.qualified_by_key(&Key::new(Family::WorkExecution, work_item_id))?
                        {
                            if let PreparedInputEvidence::WorkExecution {
                                work_item_id: wid,
                                record,
                            } = &work_ev.record
                            {
                                state.work_items.insert(wid.clone(), record.clone());
                            }
                        }
                    }
                }
                state
                    .attempts
                    .insert(attempt.attempt_id.clone(), attempt.clone());
            }
        }
        if !outcome_ids.is_empty() {
            let outcome_vec: Vec<String> = outcome_ids.into_iter().collect();
            for (_, evidence) in self.qualified_batch(Family::Outcome, &outcome_vec)? {
                if let PreparedInputEvidence::Outcome(outcome) = &evidence.record {
                    state
                        .outcomes
                        .insert(outcome.outcome_id.clone(), outcome.clone());
                }
            }
        }
        assert_invariants(&state).map_err(anyhow::Error::msg)?;
        Ok(Some(state))
    }

    pub(crate) fn recovery_source(
        &self,
        message: &MessageEnvelope,
    ) -> Result<Option<crate::runtime::provider_recovery::ProviderRecoverySource>> {
        if !holon_domain::message_has_provider_recovery_provenance(message) {
            return Ok(None);
        }
        self.check_agent_scope(&message.agent_id)?;
        let mut mandatory_roots = BTreeSet::from([Key::new(Family::Message, &message.id)]);
        if let Some((turn_id, message_id, _)) =
            crate::runtime::provider_recovery::continuity_sources(message)?
        {
            mandatory_roots.insert(Key::new(Family::Turn, turn_id));
            mandatory_roots.insert(Key::new(Family::Message, message_id));
        }
        let default_budget;
        let budget = match self.input_budget {
            Some(budget) => budget,
            None => {
                default_budget =
                    crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger::default();
                &default_budget
            }
        };
        let limits = budget.limits();
        let byte_limit = usize::try_from(
            limits
                .history_per_agent_bytes
                .checked_add(limits.pending_per_agent_bytes)
                .ok_or_else(|| anyhow::anyhow!("recovery input evidence byte limit overflow"))?,
        )?;
        let record_limit = usize::try_from(limits.record_limit)?;
        let request = super::input_evidence_snapshot::InputEvidenceLoadRequest {
            query: None,
            selected_completion_brief_ids: Default::default(),
            interrupted_sources: Default::default(),
            windows: Vec::new(),
            mandatory_roots,
            record_limit,
            byte_limit,
        };
        let captured = super::input_evidence_snapshot::prepare_scoped_input_roots_tx(
            self.tx,
            &self.scope,
            &request,
            self.liveness,
            self.scope_read,
            true,
            budget,
        )?;
        crate::runtime::provider_recovery::resolve_for_context_from_captured(&captured, message)
    }

    pub(crate) fn latest_completion_brief_for_work_item(
        &self,
        work_item_id: &str,
    ) -> Result<Option<CompletionBriefInput<'static>>> {
        if let Some(attached) = self.attached_work.as_ref() {
            let Some(head) = attached.work.latest_result(work_item_id)? else {
                return Ok(None);
            };
            let brief_key = Key::new(Family::Brief, &head.brief_id);
            if !self.is_tombstoned(&brief_key)? {
                let brief_ev = self.qualified_by_key(&brief_key)?.ok_or_else(|| {
                    anyhow::anyhow!(
                        "completion Brief {} missing without tombstone in scope",
                        head.brief_id
                    )
                })?;
                let PreparedInputEvidence::Brief(brief) = &brief_ev.record else {
                    anyhow::bail!("completion Brief family mismatch");
                };
                ensure!(
                    brief.agent_id == self.scope.agent_id
                        && brief.work_item_id.as_deref() == Some(work_item_id)
                        && brief.kind == BriefKind::Result
                        && !brief.text.is_empty(),
                    "completion report scope/head mismatch"
                );
                let content_source = match head.transcript_entry_id.as_ref() {
                    Some(entry_id) => {
                        ensure!(
                            brief.content_source.transcript_entry_id() == Some(entry_id.as_str()),
                            "completion Transcript differs from the frozen head"
                        );
                        let tr_key = Key::new(Family::Transcript, entry_id);
                        if self.is_tombstoned(&tr_key)? {
                            None
                        } else {
                            let tr_ev = self.qualified_by_key(&tr_key)?.ok_or_else(|| {
                                anyhow::anyhow!(
                                    "completion Transcript {entry_id} missing without tombstone in scope"
                                )
                            })?;
                            match &tr_ev.record {
                                PreparedInputEvidence::Transcript(entry)
                                    if entry.agent_id == self.scope.agent_id =>
                                {
                                    Some(Cow::<TranscriptEntry>::Owned(entry.clone()))
                                }
                                _ => anyhow::bail!("completion Transcript family/scope mismatch"),
                            }
                        }
                    }
                    None => None,
                };
                let source_message = match head.source_message_id.as_ref() {
                    Some(msg_id) if content_source.is_some() => {
                        ensure!(
                            content_source.as_ref().is_some_and(|entry| entry.kind
                                == TranscriptEntryKind::IncomingMessage
                                && entry.related_message_id.as_deref() == Some(msg_id.as_str())),
                            "completion Message differs from the frozen Transcript head"
                        );
                        let msg_key = Key::new(Family::Message, msg_id);
                        if self.is_tombstoned(&msg_key)? {
                            None
                        } else {
                            let msg_ev = self.qualified_by_key(&msg_key)?.ok_or_else(|| {
                                anyhow::anyhow!(
                                    "completion Message {msg_id} missing without tombstone in scope"
                                )
                            })?;
                            match &msg_ev.record {
                                PreparedInputEvidence::Message(msg)
                                    if msg.agent_id == self.scope.agent_id =>
                                {
                                    Some(Cow::<MessageEnvelope>::Owned(msg.clone()))
                                }
                                _ => anyhow::bail!("completion Message family/scope mismatch"),
                            }
                        }
                    }
                    _ => None,
                };
                return Ok(Some(CompletionBriefInput {
                    brief: Cow::Owned(brief.clone()),
                    content_source,
                    source_message,
                }));
            }
        }

        // Unattached (cold) mode: select the newest scoped, non-tombstoned
        // non-empty `Result` brief for `work_item_id`, then load its optional
        // `Transcript -> IncomingMessage` chain strictly through `self.scope`.
        let latest_brief_id: Option<String> = self
            .tx
            .query_row(
                "SELECT b.evidence_id
                 FROM briefs b
                 WHERE b.agent_id=?1
                   AND b.identity_incarnation=?2
                   AND b.work_item_id=?3
                   AND json_extract(b.payload_json,'$.kind')='result'
                   AND COALESCE(json_extract(b.payload_json,'$.text'),'')!=''
                   AND NOT EXISTS(
                       SELECT 1 FROM input_evidence_prune_tombstones t
                       WHERE t.agent_id=b.agent_id
                         AND t.identity_incarnation=b.identity_incarnation
                         AND t.family='brief'
                         AND t.record_id=b.evidence_id
                   )
                 ORDER BY b.created_at DESC, COALESCE(b.created_event_seq, 0) DESC, b.evidence_id DESC
                 LIMIT 1",
                params![
                    self.scope.agent_id,
                    i64::try_from(self.scope.identity_incarnation)?,
                    work_item_id
                ],
                |row| row.get(0),
            )
            .optional()?;
        let Some(brief_id) = latest_brief_id else {
            return Ok(None);
        };
        let Some(brief) = self.brief_by_id(&brief_id)? else {
            return Ok(None);
        };
        let content_source = match &brief.content_source {
            BriefContentSource::TranscriptEntry { entry_id, .. } => {
                self.transcript_by_id(entry_id)?
            }
            _ => None,
        };
        let source_message = match &content_source {
            Some(entry) if entry.kind == TranscriptEntryKind::IncomingMessage => entry
                .related_message_id
                .as_deref()
                .map(|id| self.message_by_id(id))
                .transpose()?
                .flatten(),
            _ => None,
        };
        Ok(Some(CompletionBriefInput {
            brief: Cow::Owned(brief),
            content_source: content_source.map(Cow::Owned),
            source_message: source_message.map(Cow::Owned),
        }))
    }

    pub(crate) fn active_waits_from_work(
        &self,
        agent_id: &str,
    ) -> Result<Option<Vec<WaitConditionRecord>>> {
        self.check_agent_scope(agent_id)?;
        if let Some(attached) = self.attached_work.as_ref() {
            return crate::context::inputs::active_waits_for_captured_work(attached.work).map(Some);
        }
        Ok(None)
    }

    pub(crate) fn work_queue_model(&self) -> Result<WorkQueueReadModel> {
        if let Some(attached) = self.attached_work.as_ref() {
            return attached
                .work
                .work_queue(attached.state, attached.triggers.to_vec());
        }
        ContextDurableRead::new(self.tx, &self.scope.agent_id).work_queue()
    }

    pub(crate) fn work_item_by_id(&self, id: &str) -> Result<Option<WorkItemRecord>> {
        if let Some(attached) = self.attached_work.as_ref() {
            return crate::context::inputs::captured_work_item(attached.work, id);
        }
        ContextDurableRead::new(self.tx, &self.scope.agent_id).work_item(id)
    }

    pub(crate) fn active_waits_fallback(&self, agent_id: &str) -> Result<Vec<WaitConditionRecord>> {
        self.check_agent_scope(agent_id)?;
        ContextDurableRead::new(self.tx, &self.scope.agent_id).active_waits(agent_id)
    }

    pub(crate) fn active_tasks(&self, agent_id: &str) -> Result<Vec<TaskRecord>> {
        self.check_agent_scope(agent_id)?;
        if let Some(tasks) = self.attached_tasks {
            let rows = active_task_records(tasks)?;
            return Ok(rows.into_iter().cloned().collect());
        }
        ContextDurableRead::new(self.tx, &self.scope.agent_id).active_tasks(agent_id)
    }

    pub(crate) fn completion_delivery_summaries<'id>(
        &self,
        agent_id: &str,
        work_item_ids: impl Iterator<Item = &'id str>,
    ) -> Result<Vec<(String, String)>> {
        self.check_agent_scope(agent_id)?;
        if let Some(attached) = self.attached_work.as_ref() {
            let mut selected = Vec::new();
            for id in work_item_ids {
                let text = attached
                    .completion_deliveries
                    .and_then(|deliveries| deliveries.summaries.get(id))
                    .ok_or_else(|| anyhow::anyhow!("completion delivery was not prepared"))?;
                if let Some(text) = text {
                    selected.push((id.to_owned(), text.clone()));
                }
            }
            return Ok(selected);
        }
        Ok(ContextDurableRead::new(self.tx, &self.scope.agent_id)
            .delivery_summaries(usize::MAX)?
            .into_iter()
            .filter(|summary| summary.agent_id == agent_id && !summary.text.is_empty())
            .map(|summary| (summary.work_item_id, summary.text))
            .collect())
    }

    pub(crate) fn admitted_settlements(
        &self,
        agent_id: &str,
        activation_id: &str,
    ) -> Result<Vec<TaskResultSettlementRecord>> {
        self.check_agent_scope(agent_id)?;
        if let Some(tasks) = self.attached_tasks {
            let rows = admitted_results(tasks, activation_id)?;
            return Ok(rows.into_iter().cloned().collect());
        }
        ContextDurableRead::new(self.tx, &self.scope.agent_id)
            .admitted_settlements(agent_id, activation_id)
    }

    pub(crate) fn prepare_admitted_settlement_rows<M: std::borrow::Borrow<MessageEnvelope>>(
        &self,
        agent_id: &str,
        activation_id: &str,
        current_message_id: &str,
        reply_limit: usize,
        read_message: impl FnMut(&str) -> Result<Option<M>>,
    ) -> Result<Vec<AdmittedSettlementInput<M>>> {
        self.check_agent_scope(agent_id)?;
        let rows = if let Some(tasks) = self.attached_tasks {
            let mut rows = admitted_results(tasks, activation_id)?;
            for row in &rows {
                if !tasks
                    .coverage
                    .result_metadata
                    .contains_key(&row.result_identity)
                {
                    return Err(TaskReadError::NeedsPreparation(
                        crate::runtime::resident_task::TaskKey::new(
                            crate::runtime::resident_task::TaskFamily::ResultSettlement,
                            &row.result_identity,
                        ),
                    )
                    .into());
                }
            }
            rows.retain(|record| {
                let metadata = &tasks.coverage.result_metadata[&record.result_identity];
                metadata.message_id != current_message_id
                    && metadata.reply_message_id.as_deref() != Some(current_message_id)
            });
            rows.into_iter().cloned().collect()
        } else {
            self.admitted_settlements(agent_id, activation_id)?
        };
        prepare_admitted_settlement_inputs(rows, current_message_id, reply_limit, read_message)
    }
}

fn current_domain_revision_tx(
    tx: &Transaction<'_>,
    table: &'static str,
    agent_id: &str,
) -> Result<Option<u64>> {
    debug_assert!(matches!(
        table,
        "work_domain_current" | "task_domain_current" | "scheduling_domain_current"
    ));
    let sql = format!("SELECT revision FROM {table} WHERE agent_id = ?1");
    let raw: Option<i64> = tx
        .query_row(&sql, [agent_id], |row| row.get(0))
        .optional()?;
    raw.map(u64::try_from).transpose().map_err(Into::into)
}

#[cfg(all(test, holon_lib_test_shard = "b"))]
#[path = "cached_scoped_evidence_reader_tests.rs"]
mod tests;
