//! Qualified, bounded input/evidence allocations. No storage capability lives here.

use super::input_evidence_budget::InputEvidenceBudgetLedger;
use crate::{
    domain::execution_protocol::{
        ExecutionAttempt, ExecutionAttemptState, ExecutionOutcomeRecord, WorkItemExecutionRecord,
    },
    types::{
        AuthorityClass, BriefRecord, MessageEnvelope, ToolExecutionRecord, TranscriptEntry,
        TurnOwner, TurnRecord,
    },
};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, VecDeque},
    sync::Arc,
};

#[path = "input_evidence_output_recall.rs"]
mod output_recall;

#[path = "input_evidence_queries.rs"]
mod queries;
pub(crate) use queries::{
    CapturedBirthInputs, InputQueryCoverage, InputQueryError, InputQueryRead, InputQuerySelection,
    OriginalInputQuerySource,
};

#[path = "input_evidence_execution.rs"]
mod execution;
pub(crate) use execution::{
    ExecutionInputCoverage, ExecutionInputDelta, ExecutionSourceCoverage, ExecutionWorkObservation,
    ExecutionWorkPresence, ObservedWorkExecution, SourceAttemptObservation,
};

pub(crate) const INPUT_EVIDENCE_POLICY: i64 = 1;
pub(crate) const LEGACY_INPUT_WINDOW: usize = 512;
pub(crate) const MAX_COMMAND_PREVIEW_INPUT_BYTES: usize = 64 * 1024;
pub(crate) const OVERSIZED_COMMAND_PREVIEW: &str =
    "[omitted: command exceeds context preview preparation limit]";
pub(crate) fn safe_command_preview(command: &str) -> String {
    if command.len() > MAX_COMMAND_PREVIEW_INPUT_BYTES {
        OVERSIZED_COMMAND_PREVIEW.to_string()
    } else if ["authorization:", "x-api-key:", "api-key:"]
        .iter()
        .any(|header| command.to_ascii_lowercase().contains(header))
    {
        "[omitted: command contains credential header]".to_string()
    } else {
        crate::tool::helpers::command_preview(command)
    }
}

pub use holon_domain::InputEvidenceScope;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum InputEvidenceFamily {
    Message,
    Turn,
    ToolExecution,
    Brief,
    Transcript,
    Attempt,
    Outcome,
    WorkExecution,
}
impl InputEvidenceFamily {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Message => "message",
            Self::Turn => "turn",
            Self::ToolExecution => "tool_execution",
            Self::Brief => "brief",
            Self::Transcript => "transcript",
            Self::Attempt => "attempt",
            Self::Outcome => "outcome",
            Self::WorkExecution => "work_execution",
        }
    }
    pub(crate) fn from_str(value: &str) -> Result<Self> {
        Ok(match value {
            "message" => Self::Message,
            "turn" => Self::Turn,
            "tool_execution" => Self::ToolExecution,
            "brief" => Self::Brief,
            "transcript" => Self::Transcript,
            "attempt" => Self::Attempt,
            "outcome" => Self::Outcome,
            "work_execution" => Self::WorkExecution,
            _ => anyhow::bail!("unsupported input evidence family: {value}"),
        })
    }
}
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub(crate) struct InputEvidenceKey {
    pub family: InputEvidenceFamily,
    pub id: String,
}
impl InputEvidenceKey {
    pub(crate) fn new(family: InputEvidenceFamily, id: impl Into<String>) -> Self {
        Self {
            family,
            id: id.into(),
        }
    }
}

/// A durable locator describes canonical bytes; it does not retain those bytes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct EvidenceLocator {
    pub scope: InputEvidenceScope,
    pub key: InputEvidenceKey,
    pub revision: u64,
    pub content_digest: String,
}
pub(crate) use holon_domain::{ToolCommandProjection, ToolContextProjection};

/// SQL already returned this exact canonical record. Project by borrowing its
/// JSON instead of serializing/cloning large command outputs into the root.
pub(crate) fn project_tool_record(record: &ToolExecutionRecord) -> Result<ToolContextProjection> {
    let output = record
        .output
        .get("result")
        .or_else(|| record.output.get("envelope").and_then(|x| x.get("result")))
        .unwrap_or(&record.output);
    let cut = |text: &str, limit: usize| text.chars().take(limit).collect::<String>();
    let disposition = output
        .get("disposition")
        .and_then(serde_json::Value::as_str);
    let task_id = output
        .get("task_handle")
        .and_then(|x| x.get("task_id"))
        .and_then(serde_json::Value::as_str);
    ensure!(
        record.id.len() <= 4096
            && record.agent_id.len() <= 4096
            && record.tool_name.len() <= 512
            && record.work_item_id.as_ref().is_none_or(|x| x.len() <= 4096)
            && record.turn_id.as_ref().is_none_or(|x| x.len() <= 4096)
            && disposition.is_none_or(|x| x.len() <= 512)
            && task_id.is_none_or(|x| x.len() <= 4096),
        "tool context metadata exceeds bounded projection"
    );
    let command = ToolCommandProjection {
        command_preview: record
            .input
            .get("cmd")
            .and_then(serde_json::Value::as_str)
            .map(safe_command_preview),
        disposition: disposition.map(str::to_owned),
        task_id: task_id.map(str::to_owned),
        exit_status: output
            .get("exit_status")
            .or_else(|| output.get("exit_code"))
            .and_then(serde_json::Value::as_i64),
        has_output_evidence: [
            "stdout_preview",
            "stderr_preview",
            "initial_output_preview",
            "stdout_artifact",
            "stderr_artifact",
        ]
        .iter()
        .any(|key| output.get(key).is_some()),
        truncated: [
            "truncated",
            "initial_output_truncated",
            "stdout_truncated",
            "stderr_truncated",
            "output_truncated",
        ]
        .iter()
        .any(|key| {
            output
                .get(key)
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false)
        }),
        has_artifact: output
            .get("artifacts")
            .and_then(serde_json::Value::as_array)
            .is_some_and(|x| !x.is_empty())
            || [
                "artifact",
                "stdout_artifact",
                "stderr_artifact",
                "output_artifact",
            ]
            .iter()
            .any(|key| output.get(key).is_some()),
    };
    let total = record
        .input
        .get("items")
        .and_then(serde_json::Value::as_array)
        .map_or(0, Vec::len);
    let mut result = ToolContextProjection {
        id: record.id.clone(),
        agent_id: record.agent_id.clone(),
        work_item_id: record.work_item_id.clone(),
        turn_id: record.turn_id.clone(),
        turn_index: record.turn_index,
        tool_name: record.tool_name.clone(),
        created_at: record.created_at,
        authority_class: record.authority_class,
        status: record.status.clone(),
        summary: cut(&record.summary, 4096),
        command,
        batch_total: total,
        batch_succeeded: 0,
        batch_failed: 0,
        batch_promoted: 0,
        batch_unknown: 0,
    };
    if record.tool_name == "ExecCommandBatch" {
        let mut seen = 0;
        if let Some(items) = output.get("items").and_then(serde_json::Value::as_array) {
            for item in items.iter().take(total) {
                seen += 1;
                let value = item.get("result").unwrap_or(item);
                if matches!(
                    value.get("disposition").and_then(serde_json::Value::as_str),
                    Some("promoted_to_task" | "already_running")
                ) {
                    result.batch_promoted += 1
                } else {
                    match value
                        .get("exit_status")
                        .or_else(|| value.get("exit_code"))
                        .and_then(serde_json::Value::as_i64)
                    {
                        Some(0) => result.batch_succeeded += 1,
                        Some(_) => result.batch_failed += 1,
                        None => result.batch_unknown += 1,
                    }
                }
            }
        }
        result.batch_unknown += total.saturating_sub(seen);
    }
    Ok(result)
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "family", content = "record", rename_all = "snake_case")]
pub(crate) enum PreparedInputEvidence {
    Message(MessageEnvelope),
    Turn(TurnRecord),
    ToolExecution(ToolContextProjection),
    Brief(BriefRecord),
    Transcript(TranscriptEntry),
    Attempt(ExecutionAttempt),
    Outcome(ExecutionOutcomeRecord),
    WorkExecution {
        work_item_id: String,
        record: WorkItemExecutionRecord,
    },
}
impl PreparedInputEvidence {
    pub(crate) fn key(&self) -> InputEvidenceKey {
        match self {
            Self::Message(x) => InputEvidenceKey::new(InputEvidenceFamily::Message, &x.id),
            Self::Turn(x) => InputEvidenceKey::new(InputEvidenceFamily::Turn, &x.turn_id),
            Self::ToolExecution(x) => {
                InputEvidenceKey::new(InputEvidenceFamily::ToolExecution, &x.id)
            }
            Self::Brief(x) => InputEvidenceKey::new(InputEvidenceFamily::Brief, &x.id),
            Self::Transcript(x) => InputEvidenceKey::new(InputEvidenceFamily::Transcript, &x.id),
            Self::Attempt(x) => InputEvidenceKey::new(InputEvidenceFamily::Attempt, &x.attempt_id),
            Self::Outcome(x) => InputEvidenceKey::new(InputEvidenceFamily::Outcome, &x.outcome_id),
            Self::WorkExecution { work_item_id, .. } => {
                InputEvidenceKey::new(InputEvidenceFamily::WorkExecution, work_item_id)
            }
        }
    }
    pub(crate) fn references(&self) -> BTreeSet<InputEvidenceKey> {
        let mut refs = BTreeSet::new();
        let mut add = |family, id: &str| {
            refs.insert(InputEvidenceKey::new(family, id));
        };
        match self {
            Self::Message(x) => {
                if let Some(id) = crate::wake_contract::agent_message_reply_reference(x) {
                    add(InputEvidenceFamily::Message, id)
                }
            }
            Self::Turn(x) => {
                if let Some(id) = x
                    .trigger
                    .as_ref()
                    .and_then(|trigger| trigger.message_id.as_deref())
                {
                    add(InputEvidenceFamily::Message, id)
                }
                for id in &x.input_message_ids {
                    add(InputEvidenceFamily::Message, id)
                }
                for id in &x.tool_execution_ids {
                    add(InputEvidenceFamily::ToolExecution, id)
                }
                for id in &x.produced_brief_ids {
                    add(InputEvidenceFamily::Brief, id)
                }
                if let Some(id) = x
                    .idle_input_batch
                    .as_ref()
                    .and_then(|batch| batch.activation_id.as_deref())
                {
                    add(InputEvidenceFamily::Attempt, id)
                }
                if let Some(replay) = &x.replay {
                    // Actual assignment owns the body; the replay address is
                    // also observed (possibly absent) for exact lineage checks.
                    add(InputEvidenceFamily::Message, &replay.source_message_id);
                    add(InputEvidenceFamily::Turn, &replay.source_turn_id);
                }
            }
            Self::Brief(x) => {
                if let Some(id) = x.related_message_id.as_deref() {
                    add(InputEvidenceFamily::Message, id)
                }
                if let Some(id) = x.content_source.transcript_entry_id() {
                    add(InputEvidenceFamily::Transcript, id)
                }
            }
            Self::Attempt(x) => {
                if let Some(id) = x.source_message_id.as_deref() {
                    add(InputEvidenceFamily::Message, id)
                }
                if let Some(id) = x.recovery_of_attempt_id.as_deref() {
                    add(InputEvidenceFamily::Attempt, id)
                }
                if let Some(id) = x.terminal_outcome_id.as_deref() {
                    add(InputEvidenceFamily::Outcome, id)
                }
                if let Some(work_item_id) = x.binding.work_item_id() {
                    add(InputEvidenceFamily::WorkExecution, work_item_id)
                }
            }
            Self::Transcript(x) => {
                if let Some(id) = x.related_message_id.as_deref() {
                    add(InputEvidenceFamily::Message, id)
                }
            }
            Self::Outcome(x) => add(InputEvidenceFamily::Attempt, &x.attempt_id),
            _ => {}
        }
        refs
    }
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct QualifiedInputEvidence {
    pub locator: EvidenceLocator,
    pub record: PreparedInputEvidence,
    pub created_at: String,
    pub order_sequence: Option<u64>,
    pub turn_index: Option<u64>,
    pub owner: Option<TurnOwner>,
    pub resident_bytes: usize,
    /// Some(empty) is an exact qualified claim-only observation. An Attempt
    /// without this metadata is not a prepared closure.
    pub attempt_turn_keys: Option<BTreeSet<InputEvidenceKey>>,
}
impl QualifiedInputEvidence {
    pub(crate) fn references(&self) -> BTreeSet<InputEvidenceKey> {
        let mut refs = self.record.references();
        if let Some(keys) = &self.attempt_turn_keys {
            refs.extend(keys.iter().cloned());
        }
        refs
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "selector", rename_all = "snake_case")]
pub(crate) enum InputWindowSelector {
    GlobalTurns,
    OwnerTurns { owner: TurnOwner },
    RecentBriefs,
    RecentTools,
    RecentTranscript,
    TrustedOperator,
}
impl InputWindowSelector {
    /// Public history policy remains <=512; only internal Turn acquisition may
    /// prepare one additional already-qualified candidate to exclude current input.
    pub(crate) fn maximum_candidates(&self) -> usize {
        LEGACY_INPUT_WINDOW
            + usize::from(matches!(self, Self::GlobalTurns | Self::OwnerTurns { .. }))
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct InputWindowCoverage {
    pub selector: InputWindowSelector,
    pub limit: usize,
    pub keys: Vec<InputEvidenceKey>,
    pub is_exhaustive: bool,
}
impl InputWindowCoverage {
    pub(crate) fn project_from_records<'a>(
        &mut self,
        records: impl Iterator<Item = &'a Arc<QualifiedInputEvidence>>,
    ) {
        let mut candidates = records
            .filter(|record| matches_selector(&record.record, &self.selector))
            .collect::<Vec<_>>();
        candidates.sort_by(|a, b| compare_record_order(b, a));
        self.is_exhaustive &= candidates.len() <= self.limit;
        self.keys = candidates
            .into_iter()
            .take(self.limit)
            .map(|record| record.locator.key.clone())
            .collect();
    }
}
/// Focused same-read-view absence of an asserted recovery source. This is not
/// ordinary lookup availability or permission to omit a required context body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct RecoverySourceAbsence {
    pub recovery_message: EvidenceLocator,
    pub source_message_id: String,
    pub source_turn_id: String,
    pub terminal_kind: crate::types::TurnTerminalKind,
    pub absent: BTreeSet<InputEvidenceKey>,
    // A branch decision never declares its target absent globally. An
    // independent strict path may still have to qualify that same record.
    pub stop: Option<RecoveryBranchStop>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub(crate) enum RecoveryBranchStop {
    ReferenceDepth(usize),
    ProviderLineageDepth(usize),
    UnprovenSource,
    TerminalDoesNotPermitRecovery(crate::types::TurnTerminalKind),
}

impl RecoverySourceAbsence {
    fn matches(&self, record: &QualifiedInputEvidence) -> bool {
        let PreparedInputEvidence::Message(message) = &record.record else {
            return false;
        };
        let Ok(Some((turn, source, terminal))) =
            super::provider_recovery::continuity_sources(message)
        else {
            return false;
        };
        self.recovery_message == record.locator
            && self.source_message_id == source
            && self.source_turn_id == turn
            && self.terminal_kind == terminal
            && (self.stop.is_some() || !self.absent.is_empty())
            && self.absent.iter().all(|key| {
                key == &InputEvidenceKey::new(InputEvidenceFamily::Message, &source)
                    || key == &InputEvidenceKey::new(InputEvidenceFamily::Turn, &turn)
            })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct ReplaySourceAbsence {
    pub replay_turn: EvidenceLocator,
    pub source_message_id: String,
    pub source_turn_id: String,
}

impl ReplaySourceAbsence {
    pub(crate) fn matches(&self, record: &QualifiedInputEvidence) -> bool {
        let PreparedInputEvidence::Turn(turn) = &record.record else {
            return false;
        };
        self.replay_turn == record.locator
            && record.locator.key.family == InputEvidenceFamily::Turn
            && record.locator.key.id == turn.turn_id
            && record.locator.scope.agent_id == turn.agent_id
            && turn.replay.as_ref().is_some_and(|replay| {
                replay.reason == "interrupted_queue_claim_reentry"
                    && !replay.source_message_id.trim().is_empty()
                    && !replay.source_turn_id.trim().is_empty()
                    && replay.source_message_id == self.source_message_id
                    && replay.source_turn_id == self.source_turn_id
            })
    }

    pub(crate) fn observes_key(&self, key: &InputEvidenceKey) -> bool {
        key == &self.replay_turn.key
            || key == &InputEvidenceKey::new(InputEvidenceFamily::Turn, &self.source_turn_id)
    }
}

pub(crate) fn replay_references(
    record: &QualifiedInputEvidence,
    absences: &BTreeMap<String, ReplaySourceAbsence>,
) -> Result<BTreeSet<InputEvidenceKey>> {
    let mut refs = record.references();
    if let PreparedInputEvidence::Turn(turn) = &record.record {
        if let Some(proof) = absences.get(&turn.turn_id) {
            ensure!(proof.matches(record), "replay absence version differs");
            refs.remove(&InputEvidenceKey::new(
                InputEvidenceFamily::Turn,
                &proof.source_turn_id,
            ));
        }
    }
    Ok(refs)
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct InputEvidenceCoverage {
    pub selected_completion_brief_ids: BTreeSet<String>,
    pub completion_source_observations:
        Vec<super::completion_sources::CompletionOptionalSourceObservation>,
    pub recovery_source_absences: BTreeMap<String, RecoverySourceAbsence>,
    pub replay_source_absences: BTreeMap<String, ReplaySourceAbsence>,
    /// Qualified incoming Messages whose raw recovery lineage was observed.
    pub recovery_lineage_messages: BTreeSet<String>,
    pub execution: ExecutionInputCoverage,
    pub windows: Vec<InputWindowCoverage>,
    pub mandatory_roots: BTreeSet<InputEvidenceKey>,
    /// Frozen qualified Transcript IDs for selected Turns, including tombstones.
    pub turn_transcript_keys: BTreeMap<String, BTreeSet<InputEvidenceKey>>,
    /// None is an actual same-view unassigned input, not a missing preparation.
    pub message_turn_keys: BTreeMap<String, Option<String>>,
    pub unavailable: BTreeSet<InputEvidenceKey>,
    pub record_limit: usize,
    pub byte_limit: usize,
}
#[derive(Debug, Clone)]
pub(crate) struct CommittedEvidenceRemoval {
    pub scope: InputEvidenceScope,
    pub key: InputEvidenceKey,
    pub revision: u64,
    pub previous_content_digest: Option<String>,
}
#[derive(Debug, Clone, Default)]
pub(crate) struct CommittedInputEvidenceDelta {
    pub query_advance:
        Option<Arc<crate::runtime_db::input_evidence_snapshot::CommittedInputQueryAdvance>>,
    pub output_recall_invalidation:
        Option<crate::runtime_db::input_evidence_snapshot::OutputRecallInvalidation>,
    pub execution: ExecutionInputDelta,
    pub records: Vec<Arc<QualifiedInputEvidence>>,
    pub removals: Vec<CommittedEvidenceRemoval>,
    pub replay_source_absences: BTreeMap<String, ReplaySourceAbsence>,
    /// Complete coverage established by this commit for newly current Turns.
    pub turn_transcript_keys: BTreeMap<String, BTreeSet<InputEvidenceKey>>,
    /// None is an actual same-view unassigned input, not a missing preparation.
    pub message_turn_keys: BTreeMap<String, Option<String>>,
}

impl CommittedInputEvidenceDelta {
    pub(super) fn is_empty(&self) -> bool {
        let Self {
            query_advance,
            output_recall_invalidation,
            execution,
            records,
            removals,
            replay_source_absences,
            turn_transcript_keys,
            message_turn_keys,
        } = self;
        let ExecutionInputDelta {
            initialized,
            sources,
            open_attempts,
            nonterminal_work_items,
            work_items,
        } = execution;
        query_advance.is_none()
            && output_recall_invalidation.is_none()
            && initialized.is_none()
            && sources.is_empty()
            && open_attempts.is_empty()
            && nonterminal_work_items.is_empty()
            && work_items.is_empty()
            && records.is_empty()
            && removals.is_empty()
            && replay_source_absences.is_empty()
            && turn_transcript_keys.is_empty()
            && message_turn_keys.is_empty()
    }
}

#[derive(Debug, Clone)]
pub(crate) struct ResidentInputEvidence {
    query: Option<Arc<InputQueryCoverage>>,
    output_recall_roots: BTreeSet<InputEvidenceKey>,
    output_recall_task: Option<super::resident_task::TaskFactLocator>,
    domain: super::versioned_domain::VersionedDomain<
        InputEvidenceKey,
        QualifiedInputEvidence,
        InputEvidenceCoverage,
    >,
    /// Exact derived windows, not a validation proof. Record writes invalidate
    /// this snapshot; selector/limit (and output) changes fail the equality check.
    window_projection: Option<Arc<Vec<InputWindowCoverage>>>,
    budget: Option<InputEvidenceBudgetLedger>,
    /// Key set proven by this instance's last full validation. A published
    /// instance is immutable until `with_committed` clones it, so the cache is
    /// exact evidence of prior validation, never a substitute for it.
    validated_keys: Option<Arc<BTreeSet<InputEvidenceKey>>>,
    /// `MutationOwner` epoch under which this resident domain was prepared or
    /// recovered, distinguishing genuine `OwnerChange` transitions from
    /// same-owner window/mandatory-root `CoverageMiss` expansions (#5810).
    prepared_owner_epoch: Option<u64>,
    /// Durable SQLite `runtime_sequences(domain='input_evidence_mutation')`
    /// cursor observed inside the preparation transaction's WAL snapshot or
    /// advanced via `CommittedInputQueryAdvance`, keeping the incremental
    /// fence strictly MVCC-aligned with `tx` (#5810).
    verified_mutation_cursor: Option<u64>,
    /// Canonical `input_evidence_birth` sequence observed when this snapshot
    /// was prepared or advanced via `CommittedInputQueryAdvance`.
    verified_birth_cursor: Option<u64>,
}
/// This object retains selected allocations, not the domain map or published root.
#[derive(Debug)]
pub(crate) struct CapturedInputEvidence {
    pub query: Option<Arc<InputQueryCoverage>>,
    #[cfg(test)]
    pub selected_completion_brief_ids: BTreeSet<String>,
    #[cfg(test)]
    pub completion_source_observations:
        Vec<super::completion_sources::CompletionOptionalSourceObservation>,
    pub recovery_source_absences: BTreeMap<String, RecoverySourceAbsence>,
    pub execution: ExecutionInputCoverage,
    pub scope: InputEvidenceScope,
    pub budget: Option<InputEvidenceBudgetLedger>,
    pub windows: Vec<InputWindowCoverage>,
    pub records: Vec<Arc<QualifiedInputEvidence>>,
    pub unavailable: BTreeSet<InputEvidenceKey>,
    /// Cloned metadata for selected Turns only; no domain/root map is retained.
    pub turn_transcript_keys: BTreeMap<String, BTreeSet<InputEvidenceKey>>,
    /// None is an actual same-view unassigned input, not a missing preparation.
    pub message_turn_keys: Arc<BTreeMap<String, Option<String>>>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub(crate) enum InputEvidenceReadError {
    #[error("input evidence was not prepared: {0:?}")]
    NeedsPreparation(InputEvidenceKey),
    #[error("mandatory input evidence is unavailable: {0:?}")]
    MissingMandatory(InputEvidenceKey),
    #[error("input evidence window was not prepared for the requested policy")]
    WindowNotPrepared,
}
impl CapturedInputEvidence {
    /// Authority validation only. Unknown/pruned/unqualified keys never become
    /// None through this proof; ordinary lookup remains strict.
    pub(crate) fn reject_proven_missing_recovery_source(
        &self,
        message: &MessageEnvelope,
    ) -> Result<()> {
        let Some(proof) = self.recovery_source_absences.get(&message.id) else {
            return Ok(());
        };
        let key = InputEvidenceKey::new(InputEvidenceFamily::Message, &message.id);
        let record = self
            .lookup(&key)?
            .ok_or_else(|| InputEvidenceReadError::NeedsPreparation(key))?;
        ensure!(
            proof.matches(record)
                && matches!(&record.record, PreparedInputEvidence::Message(stored) if stored == message),
            "recovery source absence differs from its qualified message version"
        );
        if let Some(stop) = proof.stop {
            anyhow::bail!("provider recovery branch not followed: {stop:?}");
        }
        // Any non-absent asserted source was independently prepared and must
        // still be present; a prune/missing preparation is not invalid authority.
        for key in [
            InputEvidenceKey::new(InputEvidenceFamily::Message, &proof.source_message_id),
            InputEvidenceKey::new(InputEvidenceFamily::Turn, &proof.source_turn_id),
        ] {
            if !proof.absent.contains(&key) && self.lookup(&key)?.is_none() {
                return Err(InputEvidenceReadError::NeedsPreparation(key).into());
            }
        }
        anyhow::bail!(
            "provider recovery asserted source is absent in the captured canonical read view"
        )
    }
    pub(crate) fn lookup(
        &self,
        key: &InputEvidenceKey,
    ) -> std::result::Result<Option<&Arc<QualifiedInputEvidence>>, InputEvidenceReadError> {
        self.find_address(key.family, &key.id)
            .ok_or_else(|| InputEvidenceReadError::NeedsPreparation(key.clone()))
    }
    /// Success borrows a captured address; only a missing-address error owns a key.
    pub(crate) fn lookup_borrowed(
        &self,
        family: InputEvidenceFamily,
        id: &str,
    ) -> Result<Option<&Arc<QualifiedInputEvidence>>> {
        if let Some(record) = self.find_address(family, id) {
            return Ok(record);
        }
        Err(InputEvidenceReadError::NeedsPreparation(InputEvidenceKey::new(family, id)).into())
    }
    fn find_address(
        &self,
        family: InputEvidenceFamily,
        id: &str,
    ) -> Option<Option<&Arc<QualifiedInputEvidence>>> {
        if let Some(record) = self
            .records
            .iter()
            .find(|record| record.locator.key.family == family && record.locator.key.id == id)
        {
            return Some(Some(record));
        }
        if self
            .unavailable
            .iter()
            .any(|key| key.family == family && key.id == id)
        {
            return Some(None);
        }
        None
    }
    /// Take newest K qualified window members, then return canonical chronology.
    pub(crate) fn window(
        &self,
        selector: &InputWindowSelector,
        limit: usize,
    ) -> std::result::Result<Vec<Arc<QualifiedInputEvidence>>, InputEvidenceReadError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let window = self
            .windows
            .iter()
            .find(|window| &window.selector == selector)
            .filter(|window| limit <= window.limit)
            .ok_or(InputEvidenceReadError::WindowNotPrepared)?;
        let mut records = window
            .keys
            .iter()
            .take(limit)
            .map(|key| {
                self.records
                    .iter()
                    .find(|record| &record.locator.key == key)
                    .cloned()
                    .ok_or_else(|| InputEvidenceReadError::NeedsPreparation(key.clone()))
            })
            .collect::<std::result::Result<Vec<_>, _>>()?;
        records.reverse();
        Ok(records)
    }
    pub(crate) fn transcripts_for_turns(
        &self,
        turn_ids: &[String],
    ) -> std::result::Result<Vec<Arc<QualifiedInputEvidence>>, InputEvidenceReadError> {
        let mut ids = BTreeSet::new();
        for turn_id in turn_ids {
            let Some(keys) = self.turn_transcript_keys.get(turn_id) else {
                return Err(InputEvidenceReadError::NeedsPreparation(
                    InputEvidenceKey::new(InputEvidenceFamily::Turn, turn_id),
                ));
            };
            ids.extend(keys.iter());
        }
        let mut entries = Vec::new();
        for key in ids {
            match self.lookup(key)? {
                Some(evidence)
                    if matches!(evidence.record, PreparedInputEvidence::Transcript(_)) =>
                {
                    entries.push(evidence.clone())
                }
                None => {} // Explicit prune availability remains in `unavailable`.
                _ => return Err(InputEvidenceReadError::NeedsPreparation(key.clone())),
            }
        }
        entries.sort_by(|left, right| {
            left.order_sequence
                .unwrap_or(u64::MAX)
                .cmp(&right.order_sequence.unwrap_or(u64::MAX))
                .then_with(|| left.created_at.cmp(&right.created_at))
                .then_with(|| left.locator.key.id.cmp(&right.locator.key.id))
        });
        Ok(entries)
    }
    pub(crate) fn protocol_state(
        &self,
    ) -> Result<crate::domain::execution_protocol::ExecutionProtocolState> {
        let mut state =
            crate::domain::execution_protocol::ExecutionProtocolState::empty(&self.scope.agent_id);
        for evidence in &self.records {
            match &evidence.record {
                PreparedInputEvidence::Attempt(x) => {
                    state.attempts.insert(x.attempt_id.clone(), x.clone());
                }
                PreparedInputEvidence::Outcome(x) => {
                    state.outcomes.insert(x.outcome_id.clone(), x.clone());
                }
                PreparedInputEvidence::WorkExecution {
                    work_item_id,
                    record,
                } => {
                    state
                        .work_items
                        .insert(work_item_id.clone(), record.clone());
                }
                _ => {}
            }
        }
        crate::domain::execution_protocol::assert_invariants(&state).map_err(anyhow::Error::msg)?;
        Ok(state)
    }
}
impl ResidentInputEvidence {
    pub(crate) fn bootstrap(
        scope: InputEvidenceScope,
        records: Vec<Arc<QualifiedInputEvidence>>,
        coverage: InputEvidenceCoverage,
    ) -> Result<Self> {
        Self::bootstrap_with_query(scope, records, coverage, None)
    }
    pub(crate) fn bootstrap_with_query(
        scope: InputEvidenceScope,
        records: Vec<Arc<QualifiedInputEvidence>>,
        coverage: InputEvidenceCoverage,
        query: Option<InputQueryCoverage>,
    ) -> Result<Self> {
        ensure!(
            scope.identity_incarnation > 0 && !scope.agent_id.is_empty(),
            "invalid input evidence scope"
        );
        let mut map = BTreeMap::new();
        for record in records {
            ensure!(
                record.locator.scope == scope,
                "input evidence scope mismatch"
            );
            let key = record.record.key();
            ensure!(key == record.locator.key, "input evidence key mismatch");
            if let Some(previous) = map.insert(key, record.clone()) {
                ensure!(
                    previous == record,
                    "conflicting bootstrap evidence allocation"
                );
            }
        }
        let mut result = Self {
            query: query.map(Arc::new),
            output_recall_roots: BTreeSet::new(),
            output_recall_task: None,
            domain: super::versioned_domain::VersionedDomain::new("Input", scope, coverage, map)?,
            window_projection: None,
            budget: None,
            validated_keys: None,
            prepared_owner_epoch: None,
            verified_mutation_cursor: None,
            verified_birth_cursor: None,
        };
        result.trim_and_validate()?;
        Ok(result)
    }
    pub(crate) fn with_budget(mut self, budget: InputEvidenceBudgetLedger) -> Result<Self> {
        self.budget = Some(budget);
        Ok(self)
    }
    pub(crate) fn with_owner_epoch(mut self, owner_epoch: u64) -> Self {
        self.prepared_owner_epoch = Some(owner_epoch);
        self
    }
    pub(crate) fn prepared_owner_epoch(&self) -> Option<u64> {
        self.prepared_owner_epoch
    }
    pub(crate) fn with_incremental_fence(
        mut self,
        mutation_cursor: Option<u64>,
        birth_cursor: Option<u64>,
    ) -> Self {
        self.verified_mutation_cursor = mutation_cursor;
        self.verified_birth_cursor = birth_cursor;
        self
    }
    pub(crate) fn incremental_fence(&self) -> (Option<u64>, Option<u64>) {
        (self.verified_mutation_cursor, self.verified_birth_cursor)
    }
    pub(crate) fn optional_query_coverage(&self) -> Option<&Arc<InputQueryCoverage>> {
        self.query.as_ref()
    }
    pub(crate) fn records_map(&self) -> &BTreeMap<InputEvidenceKey, Arc<QualifiedInputEvidence>> {
        self.domain.records()
    }

    pub(crate) fn scope(&self) -> &InputEvidenceScope {
        self.domain.scope()
    }
    pub(crate) fn coverage(&self) -> &InputEvidenceCoverage {
        self.domain.coverage()
    }
    pub(crate) fn belongs_to(&self, scope: &InputEvidenceScope) -> bool {
        self.scope() == scope
    }
    pub(crate) fn mandatory_roots(&self) -> &BTreeSet<InputEvidenceKey> {
        &self.coverage().mandatory_roots
    }
    /// A scheduler needs the complete live protocol frontier, not every queued
    /// Message's source index. These IDs never qualify their record bodies.
    pub(crate) fn scheduler_execution_roots(
        &self,
    ) -> impl Iterator<Item = (InputEvidenceFamily, &str)> {
        self.coverage()
            .execution
            .open_attempt_ids
            .iter()
            .map(|id| (InputEvidenceFamily::Attempt, id.as_str()))
            .chain(
                self.coverage()
                    .execution
                    .nonterminal_work_item_ids
                    .iter()
                    .map(|id| (InputEvidenceFamily::WorkExecution, id.as_str())),
            )
    }
    pub(crate) fn nonterminal_execution_roots_after(
        &self,
        delta: &CommittedInputEvidenceDelta,
    ) -> Result<BTreeSet<InputEvidenceKey>> {
        use crate::domain::execution_protocol::{ExecutionAttemptState, WorkItemExecutionState};
        let selected = self.validated_required_keys()?;
        // Index this commit only. Later records win, including over removals,
        // without rescanning the delta for every selected record and suffix.
        let replacements = delta
            .records
            .iter()
            .map(|record| (&record.locator.key, record))
            .collect::<BTreeMap<_, _>>();
        let removals = delta
            .removals
            .iter()
            .map(|removed| &removed.key)
            .collect::<BTreeSet<_>>();
        let effective = selected
            .iter()
            .filter(|key| !removals.contains(key) && !replacements.contains_key(key))
            .filter_map(|key| self.domain.records().get(key))
            .chain(replacements.values().copied());
        Ok(effective
            .filter(|record| match &record.record {
                PreparedInputEvidence::Attempt(attempt) => {
                    attempt.state != ExecutionAttemptState::Settled
                }
                PreparedInputEvidence::WorkExecution { record, .. } => {
                    !matches!(record.state, WorkItemExecutionState::Terminal { .. })
                }
                _ => false,
            })
            .map(|record| record.locator.key.clone())
            .collect())
    }
    pub(crate) fn capture(&self) -> Result<CapturedInputEvidence> {
        self.capture_inner()
    }
    fn capture_inner(&self) -> Result<CapturedInputEvidence> {
        let selected = self.validated_required_keys()?;
        let coverage = self.coverage();
        let captured = CapturedInputEvidence {
            query: self.query.clone(),
            #[cfg(test)]
            selected_completion_brief_ids: coverage.selected_completion_brief_ids.clone(),
            #[cfg(test)]
            completion_source_observations: coverage.completion_source_observations.clone(),
            recovery_source_absences: coverage.recovery_source_absences.clone(),
            execution: coverage.execution.clone(),
            scope: self.scope().clone(),
            budget: self.budget.clone(),
            windows: coverage.windows.clone(),
            records: selected
                .iter()
                .filter_map(|key| self.domain.records().get(key).cloned())
                .collect(),
            unavailable: coverage.unavailable.clone(),
            turn_transcript_keys: coverage.turn_transcript_keys.clone(),
            message_turn_keys: Arc::new(coverage.message_turn_keys.clone()),
        };
        captured.protocol_state()?;
        Ok(captured)
    }
    /// Request selection already owns a validated temporary domain. Move its
    /// metadata instead of cloning a second coverage before dropping the first.
    fn into_capture(self) -> Result<CapturedInputEvidence> {
        let selected = self.validated_required_keys()?;
        ensure!(
            self.domain
                .records()
                .keys()
                .all(|key| selected.contains(key)),
            "input capture contains unselected records"
        );
        let (scope, coverage, map) = self.domain.into_parts();
        let mut records = Vec::with_capacity(map.len());
        records.extend(map.into_values());
        let captured = CapturedInputEvidence {
            query: self.query,
            #[cfg(test)]
            selected_completion_brief_ids: coverage.selected_completion_brief_ids,
            #[cfg(test)]
            completion_source_observations: coverage.completion_source_observations,
            recovery_source_absences: coverage.recovery_source_absences,
            execution: coverage.execution,
            scope,
            budget: self.budget,
            windows: coverage.windows,
            records,
            unavailable: coverage.unavailable,
            turn_transcript_keys: coverage.turn_transcript_keys,
            message_turn_keys: Arc::new(coverage.message_turn_keys),
        };
        captured.protocol_state()?;
        Ok(captured)
    }
    /// A request owns only its selected closure. Resident mandatory roots also
    /// contain other accepted inputs and must not be pinned by every prompt.
    pub(crate) fn capture_for_request(
        &self,
        request: &crate::runtime_db::input_evidence_snapshot::InputEvidenceLoadRequest,
    ) -> Result<CapturedInputEvidence> {
        self.validate_request_query(request)?;
        self.validate_capture_selectors(request)?;
        self.capture_request_inner(request, false)?
            .context("owning Input capture omitted its result")
    }
    /// Check selected availability at preparation without constructing and
    /// discarding an owning capture. Consumers still perform the complete
    /// capture, protocol validation and allocation admission before use.
    pub(crate) fn validate_prepared_request(
        &self,
        request: &crate::runtime_db::input_evidence_snapshot::InputEvidenceLoadRequest,
    ) -> Result<()> {
        self.validate_request_query(request)?;
        self.capture_request_inner(request, true).map(|_| ())
    }
    fn validate_capture_selectors(
        &self,
        request: &crate::runtime_db::input_evidence_snapshot::InputEvidenceLoadRequest,
    ) -> Result<()> {
        let coverage = self.coverage();
        let records = self.domain.records();
        for key in &request.mandatory_roots {
            if !records.contains_key(key) && !coverage.unavailable.contains(key) {
                return Err(InputEvidenceReadError::NeedsPreparation(key.clone()).into());
            }
        }
        for id in &request.selected_completion_brief_ids {
            // A committed, resident head can enter a new completion selection.
            // The capture below still proves its whole requested closure;
            // only exact existing observations can omit an optional source.
            if !coverage.selected_completion_brief_ids.contains(id)
                && !records.contains_key(&InputEvidenceKey::new(InputEvidenceFamily::Brief, id))
            {
                return Err(
                    InputEvidenceReadError::NeedsPreparation(InputEvidenceKey::new(
                        InputEvidenceFamily::Brief,
                        id,
                    ))
                    .into(),
                );
            }
        }
        for (index, wanted) in request.windows.iter().enumerate() {
            ensure!(
                !request.windows[..index]
                    .iter()
                    .any(|other| other.selector == wanted.selector),
                "duplicate input request selector"
            );
            if !coverage.windows.iter().any(|prepared| {
                prepared.selector == wanted.selector && wanted.limit <= prepared.limit
            }) {
                return Err(InputEvidenceReadError::WindowNotPrepared.into());
            }
        }
        Ok(())
    }
    fn validate_request_query(
        &self,
        request: &crate::runtime_db::input_evidence_snapshot::InputEvidenceLoadRequest,
    ) -> Result<()> {
        if let Some(query) = &request.query {
            ensure!(
                self.budget
                    .as_ref()
                    .is_none_or(|budget| query.ledger.same_ledger(budget)),
                "Input query ledger differs"
            );
            let accepted = self
                .query
                .as_ref()
                .context(InputQueryError::NeedsPreparation)?;
            accepted.validate_selection(&query.selection)?;
        }
        Ok(())
    }
    /// A subset of the already validated closure needs no throwaway owning
    /// capture. A false result is inconclusive, not permission to read SQL.
    pub(crate) fn preparation_request_is_covered(
        &self,
        request: &crate::runtime_db::input_evidence_snapshot::InputEvidenceLoadRequest,
    ) -> Result<bool> {
        self.validate_request_query(request)?;
        let coverage = self.coverage();
        let records = self.domain.records();

        if !request.mandatory_roots.is_subset(&coverage.mandatory_roots) {
            return Ok(false);
        }
        // A new completion designation cannot strengthen an already strict
        // mandatory/window path in this validated publication. An arbitrary
        // resident candidate still needs the complete request capture below.
        for id in request
            .selected_completion_brief_ids
            .difference(&coverage.selected_completion_brief_ids)
        {
            let is_head =
                |key: &InputEvidenceKey| key.family == InputEvidenceFamily::Brief && key.id == *id;
            if !records.keys().any(is_head)
                || (!coverage.mandatory_roots.iter().any(is_head)
                    && !coverage
                        .windows
                        .iter()
                        .any(|window| window.keys.iter().any(is_head)))
            {
                return Ok(false);
            }
        }
        // Dropping a completion-only head can strengthen an optional edge.
        // A separate mandatory/window path already proved the whole strict
        // closure, so removing that head needs no second owning projection.
        for id in coverage
            .selected_completion_brief_ids
            .difference(&request.selected_completion_brief_ids)
        {
            let is_head =
                |key: &InputEvidenceKey| key.family == InputEvidenceFamily::Brief && key.id == *id;
            if !coverage.mandatory_roots.iter().any(is_head)
                && !coverage
                    .windows
                    .iter()
                    .any(|window| window.keys.iter().any(is_head))
            {
                return Ok(false);
            }
        }
        for source in &request.interrupted_sources {
            let Some(observed) = coverage.execution.sources.get(source) else {
                return Ok(false);
            };
            // The same-view index proves an empty candidate set without an
            // owning closure probe. Actual interrupted bodies still need it.
            if observed.attempts.values().any(|attempt| {
                !attempt.pruned && attempt.state == ExecutionAttemptState::Interrupted
            }) {
                return Ok(false);
            }
        }
        for (index, wanted) in request.windows.iter().enumerate() {
            ensure!(
                !request.windows[..index]
                    .iter()
                    .any(|other| other.selector == wanted.selector),
                "duplicate input request selector"
            );
            if !coverage.windows.iter().any(|prepared| {
                prepared.selector == wanted.selector && wanted.limit <= prepared.limit
            }) {
                return Ok(false);
            }
        }
        for key in &request.mandatory_roots {
            if let Some(record) = records.get(key) {
                if let PreparedInputEvidence::Message(message) = &record.record {
                    // Writer-supplied bodies alone do not prove recovery lineage.
                    if super::turn::TurnModelSelection::message_has_provider_recovery_provenance(
                        message,
                    ) && !coverage.recovery_lineage_messages.contains(&key.id)
                    {
                        return Ok(false);
                    }
                }
            }
        }
        Ok(true)
    }
    /// Borrow an explicit mandatory root only after the complete same-view
    /// preparation proof. None leaves the caller's exact capture path intact.
    pub(crate) fn lookup_prepared_request_root(
        &self,
        request: &crate::runtime_db::input_evidence_snapshot::InputEvidenceLoadRequest,
        family: InputEvidenceFamily,
        id: &str,
    ) -> Result<Option<&Arc<QualifiedInputEvidence>>> {
        if !self.preparation_request_is_covered(request)? {
            return Ok(None);
        }
        Ok(request
            .mandatory_roots
            .iter()
            .find(|key| key.family == family && key.id == id)
            .and_then(|key| self.domain.records().get(key)))
    }
    fn capture_request_inner(
        &self,
        request: &crate::runtime_db::input_evidence_snapshot::InputEvidenceLoadRequest,
        validation_only: bool,
    ) -> Result<Option<CapturedInputEvidence>> {
        use InputEvidenceReadError::WindowNotPrepared;
        self.validate_capture_selectors(request)?;
        let current_coverage = self.coverage();
        let records = self.domain.records();
        // A writer may have supplied the incoming body without observing its
        // asserted lineage. Only an explicit request can require that SQL view.
        let requested_messages = request
            .mandatory_roots
            .iter()
            .filter(|key| key.family == InputEvidenceFamily::Message)
            .map(|key| key.id.clone())
            .chain(request.interrupted_sources.iter().cloned())
            .collect::<BTreeSet<_>>();
        for id in requested_messages {
            let key = InputEvidenceKey::new(InputEvidenceFamily::Message, &id);
            if let Some(record) = records.get(&key) {
                if let PreparedInputEvidence::Message(message) = &record.record {
                    if matches!(
                        super::provider_recovery::continuity_sources(message),
                        Ok(Some(_))
                    ) && !current_coverage.recovery_lineage_messages.contains(&id)
                    {
                        return Err(InputEvidenceReadError::NeedsPreparation(key).into());
                    }
                }
            }
        }
        let mut windows = Vec::new();
        let mut mandatory_roots = request.mandatory_roots.clone();
        mandatory_roots.extend(
            current_coverage
                .execution
                .required_interrupted_body_keys(&request.interrupted_sources)?,
        );
        let mut selected = mandatory_roots.clone();
        let query = request
            .query
            .as_ref()
            .map(|query| {
                self.query
                    .as_ref()
                    .context(InputQueryError::NeedsPreparation)?
                    .for_selection(&query.selection)
            })
            .transpose()?;
        if let Some(query) = &query {
            selected.extend(query.observation_keys().cloned());
        }
        selected.extend(
            request
                .selected_completion_brief_ids
                .iter()
                .map(|id| InputEvidenceKey::new(InputEvidenceFamily::Brief, id)),
        );
        selected.extend(
            current_coverage
                .execution
                .required_body_keys(&request.mandatory_roots),
        );
        for wanted in &request.windows {
            let prepared = current_coverage
                .windows
                .iter()
                .find(|window| window.selector == wanted.selector)
                .filter(|window| wanted.limit <= window.limit)
                .ok_or(WindowNotPrepared)?;
            let keys = prepared
                .keys
                .iter()
                .take(wanted.limit)
                .cloned()
                .collect::<Vec<_>>();
            selected.extend(keys.iter().cloned());
            windows.push(InputWindowCoverage {
                selector: wanted.selector.clone(),
                limit: wanted.limit,
                is_exhaustive: prepared.is_exhaustive && keys.len() == prepared.keys.len(),
                keys,
            });
        }

        let strict_roots = mandatory_roots
            .iter()
            .cloned()
            .chain(
                current_coverage
                    .execution
                    .required_body_keys(&request.mandatory_roots),
            )
            .chain(
                windows
                    .iter()
                    .flat_map(|window| window.keys.iter().cloned()),
            )
            .collect();
        selected = self.completion_closure(
            selected,
            strict_roots,
            &request.selected_completion_brief_ids,
            request.record_limit,
        )?;
        for key in &selected {
            if !records.contains_key(key) && !current_coverage.unavailable.contains(key) {
                return Err(InputEvidenceReadError::NeedsPreparation(key.clone()).into());
            }
        }
        if validation_only {
            return Ok(None);
        }
        let turns = current_coverage
            .turn_transcript_keys
            .iter()
            .filter(|(id, _)| {
                selected.contains(&InputEvidenceKey::new(InputEvidenceFamily::Turn, *id))
            })
            .map(|(id, keys)| (id.clone(), keys.clone()))
            .collect();
        let assignments = current_coverage
            .message_turn_keys
            .iter()
            .filter(|(id, _)| {
                selected.contains(&InputEvidenceKey::new(InputEvidenceFamily::Message, *id))
            })
            .map(|(id, turn)| (id.clone(), turn.clone()))
            .collect();
        let mut source_ids = selected
            .iter()
            .filter(|key| key.family == InputEvidenceFamily::Message)
            .map(|key| key.id.clone())
            .collect::<BTreeSet<_>>();
        source_ids.extend(request.interrupted_sources.iter().cloned());
        let coverage = InputEvidenceCoverage {
            selected_completion_brief_ids: request.selected_completion_brief_ids.clone(),
            completion_source_observations: current_coverage
                .completion_source_observations
                .iter()
                .filter(|proof| {
                    request
                        .selected_completion_brief_ids
                        .contains(&proof.head.key.id)
                })
                .cloned()
                .collect(),
            recovery_source_absences: current_coverage
                .recovery_source_absences
                .iter()
                .filter(|(id, _)| {
                    selected.contains(&InputEvidenceKey::new(InputEvidenceFamily::Message, *id))
                })
                .map(|(id, proof)| (id.clone(), proof.clone()))
                .collect(),
            recovery_lineage_messages: current_coverage
                .recovery_lineage_messages
                .iter()
                .filter(|id| {
                    selected.contains(&InputEvidenceKey::new(InputEvidenceFamily::Message, *id))
                })
                .cloned()
                .collect(),
            replay_source_absences: current_coverage
                .replay_source_absences
                .iter()
                .filter(|(id, _)| {
                    selected.contains(&InputEvidenceKey::new(InputEvidenceFamily::Turn, *id))
                })
                .map(|(id, proof)| (id.clone(), proof.clone()))
                .collect(),
            execution: current_coverage.execution.for_sources(
                &source_ids,
                &selected_execution_work_ids(
                    &selected
                        .iter()
                        .filter_map(|key| records.get(key))
                        .collect::<Vec<_>>(),
                    &selected,
                ),
            ),
            windows,
            mandatory_roots,
            turn_transcript_keys: turns,
            message_turn_keys: assignments,
            unavailable: current_coverage
                .unavailable
                .intersection(&selected)
                .cloned()
                .collect(),
            record_limit: request.record_limit,
            byte_limit: request.byte_limit,
        };
        let mut selected_domain = Self::bootstrap_with_query(
            self.scope().clone(),
            selected
                .iter()
                .filter_map(|key| records.get(key).cloned())
                .collect(),
            coverage,
            query,
        )?;
        selected_domain.budget = self.budget.clone();
        let captured = selected_domain.into_capture()?;
        for source in &request.interrupted_sources {
            captured.execution_interrupted_attempts_for_source(source)?;
        }
        Ok(Some(captured))
    }
    /// `mandatory_roots` is the actual committed queue/protocol/root selection,
    /// supplied by the owner installer, never inferred from command arguments.
    /// No Input write or selection change means the original publication and
    /// its allocation guards are still exact, not a new candidate to validate.
    pub(super) fn can_retain_after(
        &self,
        delta: &CommittedInputEvidenceDelta,
        mandatory_roots: &BTreeSet<InputEvidenceKey>,
    ) -> bool {
        self.validated_keys.is_some()
            && delta.is_empty()
            && *mandatory_roots == self.coverage().mandatory_roots
    }

    pub(crate) fn with_committed(
        &self,
        delta: &CommittedInputEvidenceDelta,
        mandatory_roots: BTreeSet<InputEvidenceKey>,
    ) -> Result<Option<Self>> {
        if let Some(advance) = &delta.query_advance {
            advance.validate_delta(self.scope(), &delta.records)?;
        }
        let query_publication = delta
            .query_advance
            .as_ref()
            .map(|advance| advance.install_query(self.query.as_ref(), self.budget.as_ref()))
            .transpose()?
            .flatten();
        let mut next = self.clone();
        // The merged candidate is not the validated publication of `self`.
        next.validated_keys = None;
        // Until the original writer supplies its complete query publication,
        // an acknowledged cut must never preserve stale query completeness.
        // Existing captures retain their original cut.
        let mut removed_query_roots = false;
        if query_publication.is_none()
            && (delta.query_advance.is_some()
                || !delta.records.is_empty()
                || !delta.removals.is_empty()
                || delta.output_recall_invalidation.is_some())
        {
            removed_query_roots = next.query.take().is_some();
        }
        // A real D3 write invalidates read-only recall. Old captures keep their
        // pinned bytes; the old locator cannot recreate durable qualification.
        if let Some(invalidation) = &delta.output_recall_invalidation {
            ensure!(
                invalidation.belongs_to(self.scope()),
                "Output invalidation scope differs"
            );
        }
        if delta.output_recall_invalidation.is_some()
            || !delta.records.is_empty()
            || !delta.removals.is_empty()
            || delta.execution.initialized.is_some()
            || !delta.execution.sources.is_empty()
            || !delta.execution.open_attempts.is_empty()
            || !delta.execution.nonterminal_work_items.is_empty()
            || !delta.execution.work_items.is_empty()
        {
            let removed_recall_roots = !next.output_recall_roots.is_empty();
            next.output_recall_roots.clear();
            next.output_recall_task = None;
            // Only a changed selection needs an intermediate trim. Every
            // merged cut still receives full validation below.
            if removed_query_roots || removed_recall_roots {
                next.trim_and_validate()?;
                next.validated_keys = None;
            }
        }
        let changed = delta
            .records
            .iter()
            .map(|record| &record.locator.key)
            .chain(delta.removals.iter().map(|removal| &removal.key))
            .collect::<BTreeSet<_>>();
        next.domain
            .coverage_mut()
            .replay_source_absences
            .retain(|_, proof| !changed.iter().any(|key| proof.observes_key(key)));
        next.domain
            .coverage_mut()
            .selected_completion_brief_ids
            .retain(|id| {
                let head_key = InputEvidenceKey::new(InputEvidenceFamily::Brief, id);
                if changed.contains(&head_key) {
                    return false;
                }
                if self
                    .coverage()
                    .completion_source_observations
                    .iter()
                    .any(|proof| {
                        proof.head.key == head_key
                            && changed.iter().any(|key| proof.observes_key(key))
                    })
                {
                    return false;
                }
                let Some(head) = self.domain.records().get(&head_key) else {
                    return false;
                };
                let PreparedInputEvidence::Brief(brief) = &head.record else {
                    return false;
                };
                if let Some(source) = brief.content_source.transcript_entry_id() {
                    let source_key = InputEvidenceKey::new(InputEvidenceFamily::Transcript, source);
                    if changed.contains(&source_key) {
                        return false;
                    }
                    if self
                        .domain
                        .records()
                        .get(&source_key)
                        .is_some_and(|record| match &record.record {
                            PreparedInputEvidence::Transcript(entry) => {
                                entry.related_message_id.as_ref().is_some_and(|id| {
                                    changed.contains(&InputEvidenceKey::new(
                                        InputEvidenceFamily::Message,
                                        id,
                                    ))
                                })
                            }
                            _ => false,
                        })
                    {
                        return false;
                    }
                }
                true
            });
        {
            let (_, next_coverage, _) = next.domain.parts_mut();
            let retained_briefs = &next_coverage.selected_completion_brief_ids;
            next_coverage
                .completion_source_observations
                .retain(|proof| retained_briefs.contains(&proof.head.key.id));
        }
        // An actual source/body write invalidates only related observations.
        // The next explicit owner preparation re-observes absence/presence.
        next.domain
            .coverage_mut()
            .recovery_source_absences
            .retain(|_, proof| {
                !delta.records.iter().any(|record| {
                    record.locator.key == proof.recovery_message.key
                        || record.locator.key
                            == InputEvidenceKey::new(
                                InputEvidenceFamily::Message,
                                &proof.source_message_id,
                            )
                        || record.locator.key
                            == InputEvidenceKey::new(
                                InputEvidenceFamily::Turn,
                                &proof.source_turn_id,
                            )
                }) && !delta.removals.iter().any(|record| {
                    record.key == proof.recovery_message.key
                        || record.key
                            == InputEvidenceKey::new(
                                InputEvidenceFamily::Message,
                                &proof.source_message_id,
                            )
                        || record.key
                            == InputEvidenceKey::new(
                                InputEvidenceFamily::Turn,
                                &proof.source_turn_id,
                            )
                })
            });
        next.domain.coverage_mut().mandatory_roots = mandatory_roots;
        next.domain
            .coverage_mut()
            .execution
            .apply(&delta.execution)?;
        for locator in &delta.removals {
            ensure!(locator.scope == *self.scope(), "removal scope mismatch");
            if let Some(old) = next.domain.records().get(&locator.key) {
                ensure!(
                    locator.revision > old.locator.revision,
                    "stale evidence removal"
                );
                if old.locator.revision > 0
                    && old.locator.revision.checked_add(1) == Some(locator.revision)
                {
                    ensure!(
                        locator.previous_content_digest.as_ref()
                            == Some(&old.locator.content_digest),
                        "evidence removal differs from its immediate predecessor"
                    );
                }
            }
            if next
                .coverage()
                .windows
                .iter()
                .any(|window| !window.is_exhaustive && window.keys.contains(&locator.key))
            {
                return Ok(None);
            }
            next.window_projection = None;
            next.domain.records_mut().remove(&locator.key);
            next.domain
                .coverage_mut()
                .unavailable
                .insert(locator.key.clone());
        }
        for record in &delta.records {
            if let PreparedInputEvidence::Message(message) = &record.record {
                ensure!(
                    delta.message_turn_keys.contains_key(&message.id),
                    "committed Message is missing its canonical assignment observation"
                );
            }
            ensure!(
                record.locator.scope == *self.scope() && record.locator.key == record.record.key(),
                "committed evidence scope/key mismatch"
            );
            if let Some(old) = next.domain.records().get(&record.locator.key) {
                if old.locator.revision == record.locator.revision {
                    ensure!(
                        old.as_ref() == record.as_ref(),
                        "same revision has different evidence"
                    );
                    continue;
                }
                ensure!(
                    old.locator.revision < record.locator.revision,
                    "stale committed evidence"
                );
            }
            next.domain
                .coverage_mut()
                .unavailable
                .remove(&record.locator.key);
            next.window_projection = None;
            next.domain
                .records_mut()
                .insert(record.locator.key.clone(), record.clone());
        }
        for (message_id, turn) in &delta.message_turn_keys {
            next.domain
                .coverage_mut()
                .message_turn_keys
                .insert(message_id.clone(), turn.clone());
        }
        for (id, proof) in &delta.replay_source_absences {
            ensure!(
                delta
                    .records
                    .iter()
                    .any(|record| { record.locator.key.id == *id && proof.matches(record) }),
                "committed replay absence has no exact final Turn"
            );
            next.domain
                .coverage_mut()
                .replay_source_absences
                .insert(id.clone(), proof.clone());
        }
        for (turn_id, keys) in &delta.turn_transcript_keys {
            ensure!(
                keys.iter()
                    .all(|key| key.family == InputEvidenceFamily::Transcript),
                "Turn transcript frontier contains another evidence family"
            );
            next.domain
                .coverage_mut()
                .turn_transcript_keys
                .insert(turn_id.clone(), keys.clone());
        }
        for evidence in &delta.records {
            if let PreparedInputEvidence::Transcript(entry) = &evidence.record {
                for keys in next.domain.coverage_mut().turn_transcript_keys.values_mut() {
                    keys.remove(&evidence.locator.key);
                }
                if let Some(keys) = entry
                    .data
                    .get("turn_id")
                    .and_then(serde_json::Value::as_str)
                    .and_then(|turn_id| {
                        next.domain
                            .coverage_mut()
                            .turn_transcript_keys
                            .get_mut(turn_id)
                    })
                {
                    keys.insert(evidence.locator.key.clone());
                }
            }
        }
        next.refresh_window_projection();
        // Keep the old accepted query roots through intermediate recall trim.
        // The new frontier becomes selectable only after every D3 body merges.
        if let Some(query) = query_publication {
            next.query = Some(query);
        }
        match &delta.query_advance {
            Some(advance) => {
                next.verified_birth_cursor = (self.verified_birth_cursor
                    == Some(advance.base_cursor()))
                .then_some(advance.cursor());
                match advance.mutation_advance() {
                    Some((prev_mutation, next_mutation)) => {
                        next.verified_mutation_cursor = (self.verified_mutation_cursor
                            == Some(prev_mutation))
                        .then_some(next_mutation);
                    }
                    None if !delta.records.is_empty() || !delta.removals.is_empty() => {
                        next.verified_mutation_cursor = None;
                    }
                    None => {}
                }
            }
            None if !delta.records.is_empty() || !delta.removals.is_empty() => {
                next.verified_mutation_cursor = None;
                next.verified_birth_cursor = None;
            }
            None => {}
        }
        if let Err(error) = next.trim_and_validate() {
            #[cfg(test)]
            eprintln!(
                "input commit requires preparation: agent={} validation={error:#}",
                self.scope().agent_id
            );
            #[cfg(not(test))]
            let _ = error;
            return Ok(None);
        }
        Ok(Some(next))
    }

    fn refresh_window_projection(&mut self) {
        if self.window_projection.as_deref() == Some(&self.coverage().windows) {
            return;
        }
        self.window_projection = None;
        let (_, coverage, records) = self.domain.parts_mut();
        for window in &mut coverage.windows {
            window.project_from_records(records.values());
        }
        self.window_projection = Some(Arc::new(coverage.windows.clone()));
    }

    fn references(&self, record: &QualifiedInputEvidence) -> Result<BTreeSet<InputEvidenceKey>> {
        let coverage = self.coverage();
        let records = self.domain.records();
        let mut refs = replay_references(record, &coverage.replay_source_absences)?;
        if let PreparedInputEvidence::Message(message) = &record.record {
            let observation = coverage
                .recovery_source_absences
                .get(&message.id)
                .filter(|proof| proof.matches(record));
            if let Some((turn, source, _)) =
                (coverage.recovery_lineage_messages.contains(&message.id)
                    && observation.is_none_or(|proof| proof.stop.is_none()))
                .then(|| {
                    super::provider_recovery::continuity_sources(message)
                        .ok()
                        .flatten()
                })
                .flatten()
            {
                let source_key = InputEvidenceKey::new(InputEvidenceFamily::Message, &source);
                let lineage_roots = BTreeSet::from([
                    source_key.clone(),
                    InputEvidenceKey::new(InputEvidenceFamily::Turn, turn),
                ]);
                for key in &lineage_roots {
                    if observation.is_none_or(|proof| !proof.absent.contains(key)) {
                        refs.insert(key.clone());
                    }
                }
                if observation.is_none() {
                    // Every observed hop needs its complete candidate bodies,
                    // including after a request slices the prepared domain.
                    coverage.execution.source(&source)?;
                    refs.extend(coverage.execution.required_body_keys(&lineage_roots));
                    if let Some(source_record) = records.get(&source_key) {
                        if let PreparedInputEvidence::Message(source_message) =
                            &source_record.record
                        {
                            if matches!(
                                super::provider_recovery::continuity_sources(source_message),
                                Ok(Some(_))
                            ) && !coverage.recovery_lineage_messages.contains(&source)
                            {
                                return Err(
                                    InputEvidenceReadError::NeedsPreparation(source_key).into()
                                );
                            }
                        }
                    }
                }
            }
            if let Some(id) = &message.work_item_id {
                let key = InputEvidenceKey::new(InputEvidenceFamily::WorkExecution, id);
                if coverage
                    .execution
                    .work_items
                    .get(id)
                    .is_some_and(|x| x.presence == ExecutionWorkPresence::Present)
                    || records.contains_key(&key)
                {
                    refs.insert(key);
                }
            }
            if let Some(Some(turn_id)) = coverage.message_turn_keys.get(&message.id) {
                refs.insert(InputEvidenceKey::new(InputEvidenceFamily::Turn, turn_id));
            }
        }
        if let PreparedInputEvidence::Turn(turn) = &record.record {
            if let Some(keys) = coverage.turn_transcript_keys.get(&turn.turn_id) {
                refs.extend(keys.iter().cloned());
            }
        }
        Ok(refs)
    }
    fn completion_closure(
        &self,
        roots: BTreeSet<InputEvidenceKey>,
        strict_roots: BTreeSet<InputEvidenceKey>,
        heads: &BTreeSet<String>,
        _record_limit: usize,
    ) -> Result<BTreeSet<InputEvidenceKey>> {
        use super::completion_sources::{completion_references, CompletionInputPath};
        let records = self.domain.records();
        let coverage = self.coverage();
        let mut selected = roots.clone();
        let initial = roots.into_iter().map(|key| {
            let path = if key.family == InputEvidenceFamily::Brief && heads.contains(&key.id) {
                CompletionInputPath::Head(key.id.clone())
            } else {
                CompletionInputPath::Strict
            };
            (key, path)
        });
        let mut pending = VecDeque::new();
        let mut scheduled = HashMap::new();
        for candidate in initial.chain(
            strict_roots
                .into_iter()
                .map(|key| (key, CompletionInputPath::Strict)),
        ) {
            scheduled
                .entry(candidate)
                .or_insert_with_key(|candidate| pending.push_back(candidate.clone()));
        }
        while let Some((key, path)) = pending.pop_front() {
            selected.insert(key.clone());

            let Some(record) = records.get(&key) else {
                continue;
            };
            let head = match &path {
                CompletionInputPath::Strict => None,
                CompletionInputPath::Head(id) | CompletionInputPath::Transcript(id) => records
                    .get(&InputEvidenceKey::new(InputEvidenceFamily::Brief, id))
                    .map(Arc::as_ref),
            };
            for candidate in completion_references(
                record,
                &path,
                head,
                &coverage.completion_source_observations,
                self.references(record)?,
            )? {
                // Membership is unordered; only the FIFO determines visit and
                // error order. Keep strict and optional paths independent.
                scheduled
                    .entry(candidate)
                    .or_insert_with_key(|candidate| pending.push_back(candidate.clone()));
            }
        }
        Ok(selected)
    }
    fn required_keys(&self) -> Result<BTreeSet<InputEvidenceKey>> {
        let coverage = self.coverage();
        let mut roots = coverage.mandatory_roots.clone();
        if let Some(query) = &self.query {
            query.validate()?;
            roots.extend(query.observation_keys().cloned());
        }
        roots.extend(self.output_recall_roots.iter().cloned());
        roots.extend(
            coverage
                .selected_completion_brief_ids
                .iter()
                .map(|id| InputEvidenceKey::new(InputEvidenceFamily::Brief, id)),
        );
        let strict = coverage
            .mandatory_roots
            .iter()
            .cloned()
            .chain(
                coverage
                    .execution
                    .required_body_keys(&coverage.mandatory_roots),
            )
            .chain(
                coverage
                    .windows
                    .iter()
                    .flat_map(|window| window.keys.iter().cloned()),
            )
            .collect::<BTreeSet<_>>();
        roots.extend(strict.iter().cloned());
        self.completion_closure(
            roots,
            strict,
            &coverage.selected_completion_brief_ids,
            coverage.record_limit,
        )
    }
    fn validated_required_keys(&self) -> Result<Arc<BTreeSet<InputEvidenceKey>>> {
        if let Some(validated) = &self.validated_keys {
            return Ok(Arc::clone(validated));
        }
        let coverage = self.coverage();
        let records = self.domain.records();
        let selected = self.required_keys()?;
        let mut mandatory = coverage.mandatory_roots.clone();
        mandatory.extend(
            coverage
                .execution
                .required_body_keys(&coverage.mandatory_roots),
        );
        let strict_roots = mandatory.clone();
        mandatory.extend(
            coverage
                .selected_completion_brief_ids
                .iter()
                .map(|id| InputEvidenceKey::new(InputEvidenceFamily::Brief, id)),
        );
        let mandatory = self.completion_closure(
            mandatory,
            strict_roots,
            &coverage.selected_completion_brief_ids,
            coverage.record_limit,
        )?;
        for key in &mandatory {
            if !records.contains_key(key) {
                if key.family == InputEvidenceFamily::WorkExecution
                    && coverage
                        .execution
                        .work_items
                        .get(&key.id)
                        .is_some_and(|x| x.presence == ExecutionWorkPresence::Absent)
                {
                    continue;
                }
                return Err(InputEvidenceReadError::MissingMandatory(key.clone()).into());
            }
        }
        for proof in &coverage.completion_source_observations {
            let head = records.get(&proof.head.key);
            let source = records.get(&proof.source.key);
            ensure!(
                coverage
                    .selected_completion_brief_ids
                    .contains(&proof.head.key.id)
                    && head
                        .zip(source)
                        .is_some_and(|(head, source)| proof.matches(head, source))
                    && !records.contains_key(&proof.declared_target)
                    && !coverage.unavailable.contains(&proof.declared_target),
                "completion optional edge has no exact qualified head/source absence"
            );
        }
        for (id, proof) in &coverage.recovery_source_absences {
            let key = InputEvidenceKey::new(InputEvidenceFamily::Message, id);
            ensure!(
                records
                    .get(&key)
                    .is_some_and(|record| proof.matches(record)),
                "recovery source absence has no matching qualified message version"
            );
            ensure!(
                proof
                    .absent
                    .iter()
                    .all(|key| !records.contains_key(key) && !coverage.unavailable.contains(key)),
                "recovery source absence overlaps prepared or pruned evidence"
            );
        }
        for (id, proof) in &coverage.replay_source_absences {
            let key = InputEvidenceKey::new(InputEvidenceFamily::Turn, id);
            let source = InputEvidenceKey::new(InputEvidenceFamily::Turn, &proof.source_turn_id);
            ensure!(
                records
                    .get(&key)
                    .is_some_and(|record| proof.matches(record)),
                "replay source absence has no matching qualified Turn version"
            );
            ensure!(
                !records.contains_key(&source) && !coverage.unavailable.contains(&source),
                "replay source absence overlaps prepared or pruned evidence"
            );
        }

        for key in &selected {
            if let Some(record) = records.get(key) {
                if matches!(record.record, PreparedInputEvidence::Attempt(_)) {
                    ensure!(
                        record.attempt_turn_keys.is_some(),
                        "selected Attempt has no canonical Turn observation"
                    );
                }
                if let PreparedInputEvidence::Message(message) = &record.record {
                    ensure!(
                        coverage.message_turn_keys.contains_key(&message.id),
                        "selected Message has no canonical assignment observation"
                    );
                }
            } else {
                ensure!(
                    coverage.unavailable.contains(key)
                        && (!coverage.mandatory_roots.contains(key)
                            || (key.family == InputEvidenceFamily::WorkExecution
                                && coverage
                                    .execution
                                    .work_items
                                    .get(&key.id)
                                    .is_some_and(|x| x.presence == ExecutionWorkPresence::Absent))),
                    "mandatory or unproven evidence is unavailable: {}:{}",
                    key.family.as_str(),
                    key.id
                );
            }
        }

        for window in &coverage.windows {
            ensure!(
                window.limit <= window.selector.maximum_candidates(),
                "input history policy exceeds qualified window"
            );
            ensure!(
                window.is_exhaustive || window.keys.len() == window.limit,
                "partial history coverage is not ready"
            );
            if matches!(window.selector, InputWindowSelector::OwnerTurns { .. }) {
                ensure!(
                    window
                        .keys
                        .iter()
                        .all(|key| coverage.turn_transcript_keys.contains_key(&key.id)),
                    "owner Turn window has missing transcript coverage"
                );
            }
        }
        Ok(Arc::new(selected))
    }
    fn trim_and_validate(&mut self) -> Result<()> {
        // Mutable candidates must earn a fresh proof, even after a prior trim.
        self.validated_keys = None;
        let selected = self.validated_required_keys()?;
        let mut removed = false;
        let (_, coverage, records) = self.domain.parts_mut();
        records.retain(|key, _| {
            let keep = selected.contains(key);
            removed |= !keep;
            keep
        });
        if removed {
            self.window_projection = None;
        }
        coverage
            .selected_completion_brief_ids
            .retain(|id| selected.contains(&InputEvidenceKey::new(InputEvidenceFamily::Brief, id)));
        let retained_briefs = &coverage.selected_completion_brief_ids;
        coverage
            .completion_source_observations
            .retain(|proof| retained_briefs.contains(&proof.head.key.id));
        coverage.recovery_lineage_messages.retain(|id| {
            selected.contains(&InputEvidenceKey::new(InputEvidenceFamily::Message, id))
        });
        coverage.recovery_source_absences.retain(|id, _| {
            selected.contains(&InputEvidenceKey::new(InputEvidenceFamily::Message, id))
        });
        coverage.replay_source_absences.retain(|id, _| {
            selected.contains(&InputEvidenceKey::new(InputEvidenceFamily::Turn, id))
        });
        let source_ids = records
            .values()
            .filter_map(|evidence| match &evidence.record {
                PreparedInputEvidence::Message(message) => Some(message.id.clone()),
                PreparedInputEvidence::Attempt(attempt) => attempt.source_message_id.clone(),
                _ => None,
            })
            .collect();
        coverage.execution = coverage.execution.for_sources(
            &source_ids,
            &selected_execution_work_ids(&records.values().collect::<Vec<_>>(), &selected),
        );
        coverage.turn_transcript_keys.retain(|turn_id, _| {
            selected.contains(&InputEvidenceKey::new(InputEvidenceFamily::Turn, turn_id))
        });
        coverage.message_turn_keys.retain(|message_id, _| {
            selected.contains(&InputEvidenceKey::new(
                InputEvidenceFamily::Message,
                message_id,
            ))
        });
        coverage.unavailable.retain(|key| selected.contains(key));
        self.validated_keys = Some(selected);
        Ok(())
    }
}
fn selected_execution_work_ids(
    records: &[&Arc<QualifiedInputEvidence>],
    selected: &BTreeSet<InputEvidenceKey>,
) -> BTreeSet<String> {
    let mut ids = selected
        .iter()
        .filter(|key| key.family == InputEvidenceFamily::WorkExecution)
        .map(|key| key.id.clone())
        .collect::<BTreeSet<_>>();
    ids.extend(
        records
            .iter()
            .filter_map(|evidence| match &evidence.record {
                PreparedInputEvidence::Message(message) => message.work_item_id.clone(),
                PreparedInputEvidence::Attempt(attempt) => {
                    attempt.binding.work_item_id().map(ToOwned::to_owned)
                }
                PreparedInputEvidence::WorkExecution { work_item_id, .. } => {
                    Some(work_item_id.clone())
                }
                _ => None,
            }),
    );
    ids
}
fn matches_selector(record: &PreparedInputEvidence, selector: &InputWindowSelector) -> bool {
    match (record, selector) {
        (PreparedInputEvidence::Turn(_), InputWindowSelector::GlobalTurns) => true,
        (PreparedInputEvidence::Turn(x), InputWindowSelector::OwnerTurns { owner }) => {
            x.effective_owner() == *owner
        }
        (PreparedInputEvidence::Brief(_), InputWindowSelector::RecentBriefs)
        | (PreparedInputEvidence::ToolExecution(_), InputWindowSelector::RecentTools)
        | (PreparedInputEvidence::Transcript(_), InputWindowSelector::RecentTranscript) => true,
        (PreparedInputEvidence::Message(x), InputWindowSelector::TrustedOperator) => {
            x.message_seq.is_some()
                && x.authority_class == AuthorityClass::OperatorInstruction
                && matches!(x.origin, crate::types::MessageOrigin::Operator { .. })
        }
        _ => false,
    }
}
fn compare_record_order(
    left: &QualifiedInputEvidence,
    right: &QualifiedInputEvidence,
) -> std::cmp::Ordering {
    let sequence = |record: &QualifiedInputEvidence| {
        if record.locator.key.family == InputEvidenceFamily::Transcript {
            Some(record.order_sequence.unwrap_or(u64::MAX))
        } else {
            record.order_sequence
        }
    };
    left.turn_index
        .cmp(&right.turn_index)
        .then_with(|| sequence(left).cmp(&sequence(right)))
        .then_with(|| left.created_at.cmp(&right.created_at))
        .then_with(|| {
            if matches!(
                left.locator.key.family,
                InputEvidenceFamily::Brief
                    | InputEvidenceFamily::ToolExecution
                    | InputEvidenceFamily::Message
            ) {
                left.locator.key.id.cmp(&right.locator.key.id)
            } else {
                right.locator.key.id.cmp(&left.locator.key.id)
            }
        })
}

#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
mod tests;

#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
#[path = "resident_input_completion_tests.rs"]
mod completion_tests;
