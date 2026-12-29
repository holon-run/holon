//! D3 qualification and coherent input/evidence preparation. Every API borrows
//! the caller's existing transaction; no connection or file fallback exists.

#[cfg(test)]
pub(super) use holon_storage::schema::INPUT_EVIDENCE_SCHEMA;

use super::context_inputs::{ContextDurableRead, ContextScopeFacts, ContextScopeRead};
use crate::{
    domain::execution_protocol::{
        ExecutionAttempt, ExecutionAttemptState, ExecutionOutcomeRecord, WorkItemExecutionRecord,
    },
    runtime::resident_input_evidence::{
        project_tool_record, replay_references, safe_command_preview, CommittedEvidenceRemoval,
        CommittedInputEvidenceDelta, EvidenceLocator, InputEvidenceCoverage,
        InputEvidenceFamily as Family, InputEvidenceKey as Key, InputEvidenceScope,
        InputWindowCoverage, InputWindowSelector, PreparedInputEvidence, QualifiedInputEvidence,
        RecoveryBranchStop, RecoverySourceAbsence, ReplaySourceAbsence, ResidentInputEvidence,
        ToolContextProjection, INPUT_EVIDENCE_POLICY, LEGACY_INPUT_WINDOW,
        MAX_COMMAND_PREVIEW_INPUT_BYTES, OVERSIZED_COMMAND_PREVIEW,
    },
    types::{
        AgentIdentityRecord, AgentRegistryStatus, BriefRecord, MessageEnvelope,
        ToolExecutionRecord, TranscriptEntry, TurnOwner, TurnRecord,
    },
};
use anyhow::{ensure, Context, Result};
use chrono::{DateTime, Utc};
use rusqlite::{params, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::Arc,
};

#[path = "input_evidence_task_output.rs"]
mod task_output;
pub(in crate::runtime_db) use task_output::{
    capture_fixed_task_output_inputs_on, initialize_output_input_relations_tx,
    prepare_authorized_task_output_domain_tx, prepare_authorized_task_output_inputs_tx,
    read_authorized_result_parent_members_tx, read_authorized_task_input_tx,
};
pub(crate) use task_output::{OutputRecallInvalidation, TaskOutputInputRecall};

#[path = "input_evidence_attempt_turn.rs"]
mod attempt_turn;
use attempt_turn::AttemptTurnProof;
pub(crate) use attempt_turn::PlainQueueSettlementTurn;

#[path = "input_evidence_provider_replay.rs"]
mod provider_replay;

#[path = "input_evidence_work_execution_upgrade.rs"]
pub(super) mod work_execution_upgrade;

#[path = "input_evidence_dispatch_briefs.rs"]
mod dispatch_briefs;
pub(crate) use dispatch_briefs::{
    qualified_dispatch_brief_material_tx, qualified_dispatch_briefs_tx,
};

#[path = "input_evidence_execution.rs"]
mod execution;
#[path = "input_evidence_work_observation.rs"]
mod execution_work;
#[path = "input_evidence_task_cleanup.rs"]
mod task_cleanup;

#[path = "input_evidence_canonical.rs"]
pub(in crate::runtime_db) mod canonical_input;
#[path = "input_native_birth.rs"]
pub(in crate::runtime_db) mod native_birth;
pub(crate) use native_birth::CommittedInputQueryAdvance;
#[path = "input_query_source.rs"]
mod query_source;

const BOUNDARY_KEY: &str = "input_evidence/v1/fixed_upgrade";
const MAX_RECORDS: usize = 65_536;
const MAX_METADATA_BYTES: usize = 64 * 1024 * 1024;
const MAX_DEPTH: usize = 64;
const TOOL_SUMMARY_CHARS: usize = 4096;
/// Maximum number of canonical rows fetched per family in one SQLite `IN (...)`
/// batch during reference-closure preparation. Keeps parameter counts well
/// below SQLite's `SQLITE_MAX_VARIABLE_NUMBER` while amortizing statement setup
/// and B-tree traversal across hundreds of records.
const INPUT_PREPARE_PREFETCH_BATCH_SIZE: usize = 256;
/// Sub-batch cap when materializing missed raw `payload_json` bodies so peak
/// transient body memory stays bounded across large-payload families.
const INPUT_PREPARE_PAYLOAD_MISS_CHUNK_SIZE: usize = 64;
/// Maximum lookahead entries inspected in the BFS queue when filling one
/// per-family prefetch batch, preventing quadratic queue scans on mixed graphs.
const INPUT_PREPARE_PREFETCH_SCAN_LIMIT: usize = 2048;

pub(crate) use prepare_attribution::Source as InputPreparationSource;

#[path = "input_evidence_preparation_failures.rs"]
pub(crate) mod preparation_failures;
pub(crate) use preparation_failures::{
    InputPreparationFailure, InputPreparationFailureKind, InputPreparationFailureTracker,
};

#[path = "input_evidence_maintenance.rs"]
pub(crate) mod maintenance;

#[path = "input_evidence_legacy_recovery.rs"]
pub(crate) mod legacy_recovery;

fn format_needs_preparation(scope: Option<&InputEvidenceScope>, detail: &str) -> String {
    match scope {
        Some(scope) => format!(
            "input evidence needs qualified preparation: {detail} (agent={} scope=incarnation:{})",
            scope.agent_id, scope.identity_incarnation
        ),
        None => format!("input evidence needs qualified preparation: {detail}"),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub(crate) enum InputEvidenceSnapshotError {
    #[error("input evidence scope is retired")]
    RetiredScope,
    #[error("{}", format_needs_preparation(scope.as_ref(), detail))]
    NeedsPreparation {
        scope: Option<InputEvidenceScope>,
        detail: String,
    },
    /// Resident input domain has not yet been prepared for this scope
    /// (normal pre-dispatch or post-invalidation transient with no prior
    /// recorded preparation failure).
    #[error(
        "input evidence not yet prepared for agent={} scope=incarnation:{}: {detail}",
        scope.agent_id,
        scope.identity_incarnation
    )]
    NotPreparedYet {
        scope: InputEvidenceScope,
        detail: &'static str,
    },
    /// Resident input domain is unprepared after one or more recorded
    /// preparation or prepared-input storage failures for this scope.
    #[error(
        "input evidence preparation failed for agent={} scope=incarnation:{}: {failure}",
        scope.agent_id,
        scope.identity_incarnation
    )]
    PreparationFailed {
        scope: InputEvidenceScope,
        detail: &'static str,
        failure: InputPreparationFailure,
    },
    /// A historical Attempt cannot prove its canonical Turn closure. The v96
    /// upgrade transaction degrades the owning seed behind an auditable record
    /// instead of aborting the whole migration (#4694); online readers keep
    /// treating it as an ordinary preparation requirement.
    #[error("input evidence needs qualified preparation: {0}")]
    UnprovableAttemptTurn(UnprovableAttemptTurn),
    #[error("input history limit {requested} exceeds fixed qualified limit {maximum}")]
    PolicyOutsideQualification { requested: usize, maximum: usize },
    #[error("input evidence resource exhausted: {0}")]
    ResourceExhausted(&'static str),
    #[error("current provider recovery source cannot be proved: message={message_id}")]
    UnprovenCurrentRecoverySource {
        agent_id: String,
        incarnation: u64,
        message_id: String,
    },
    /// A strictly referenced input-evidence record is missing with no
    /// prune tombstone. Raised only from the bootstrap source, where the
    /// same transaction confirmed the owning scope's current incarnation,
    /// so the constructor can isolate the single owning agent (#4976);
    /// every other reader keeps the ordinary preparation requirement.
    #[error("input evidence strict reference unavailable without tombstone: {evidence_id}")]
    StrictReferenceMissingWithoutTombstone {
        agent_id: String,
        incarnation: u64,
        evidence_id: String,
    },
}

/// Which certified agent-local inconsistency a constructor failure proved.
/// The quarantine reason and fixed detail code derive from this
/// classification (#4976).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ConstructorQuarantineSource {
    /// The current provider recovery input cannot be proved (#4962).
    ProviderRecoverySourceUnproven,
    /// A strictly referenced input-evidence record is missing with no
    /// prune tombstone (#4976).
    StrictInputEvidenceReferenceMissing,
    WorkProjectionConflict,
    TaskProjectionConflict,
}

/// Evidence minted at the canonical read point, before the bootstrap
/// boundary independently certifies the result of that transaction attempt.
#[derive(Debug, thiserror::Error)]
#[error("canonical constructor projection disagrees with its payload")]
pub(crate) struct ScopedConstructorFailure {
    pub(crate) agent_id: String,
    pub(crate) incarnation: u64,
    pub(crate) kind: ConstructorQuarantineSource,
}

impl ScopedConstructorFailure {
    pub(super) fn for_scope(scope: &InputEvidenceScope, kind: ConstructorQuarantineSource) -> Self {
        Self {
            agent_id: scope.agent_id.clone(),
            incarnation: scope.identity_incarnation,
            kind,
        }
    }
}

impl InputEvidenceSnapshotError {
    pub(crate) fn needs_preparation(scope: &InputEvidenceScope, detail: impl Into<String>) -> Self {
        Self::NeedsPreparation {
            scope: Some(scope.clone()),
            detail: detail.into(),
        }
    }

    pub(crate) fn needs_preparation_optional_scope(
        scope: Option<&InputEvidenceScope>,
        detail: impl Into<String>,
    ) -> Self {
        Self::NeedsPreparation {
            scope: scope.cloned(),
            detail: detail.into(),
        }
    }

    #[cfg(test)]
    pub(crate) fn needs_preparation_unscoped(detail: impl Into<String>) -> Self {
        Self::NeedsPreparation {
            scope: None,
            detail: detail.into(),
        }
    }

    pub(crate) fn unprepared_domain(
        scope: InputEvidenceScope,
        detail: &'static str,
        last_failure: Option<InputPreparationFailure>,
    ) -> Self {
        match last_failure {
            Some(failure) => Self::PreparationFailed {
                scope,
                detail,
                failure,
            },
            None => Self::NotPreparedYet { scope, detail },
        }
    }

    /// Typed proof that this failure is bound to one agent's current
    /// incarnation inside the transaction that confirmed it. Adapt the
    /// existing InputEvidence proofs to the constructor classifier.
    pub(crate) fn certified_constructor_scope(
        &self,
    ) -> Option<(&str, u64, ConstructorQuarantineSource)> {
        match self {
            InputEvidenceSnapshotError::UnprovenCurrentRecoverySource {
                agent_id,
                incarnation,
                ..
            } => Some((
                agent_id.as_str(),
                *incarnation,
                ConstructorQuarantineSource::ProviderRecoverySourceUnproven,
            )),
            InputEvidenceSnapshotError::StrictReferenceMissingWithoutTombstone {
                agent_id,
                incarnation,
                ..
            } => Some((
                agent_id.as_str(),
                *incarnation,
                ConstructorQuarantineSource::StrictInputEvidenceReferenceMissing,
            )),
            _ => None,
        }
    }
}

pub(super) fn observed_projection_drift(record: &str) {
    tracing::debug!(
        record_id = record,
        "input evidence shadow metadata drifted from canonical payload; trusting canonical row"
    );
}

/// Attribution for a historical Attempt whose Turn closure cannot be proven
/// from the database alone. Display carries the full attribution so field
/// incidents can be traced without re-deriving payload references.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct UnprovableAttemptTurn {
    pub(crate) agent_id: String,
    pub(crate) attempt_id: String,
    /// The Turn the Attempt needs but cannot prove, when one is named.
    pub(crate) turn_id: Option<String>,
    pub(crate) source_message_id: Option<String>,
    pub(crate) reason: &'static str,
}

impl UnprovableAttemptTurn {
    fn from_attempt(
        attempt: &ExecutionAttempt,
        reason: &'static str,
        turn_id: Option<String>,
    ) -> Self {
        Self {
            agent_id: attempt.agent_id.clone(),
            attempt_id: attempt.attempt_id.clone(),
            turn_id,
            source_message_id: attempt.source_message_id.clone(),
            reason,
        }
    }
}

impl std::fmt::Display for UnprovableAttemptTurn {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "{reason} for agent {agent} attempt {attempt} turn {turn} source_message {source}",
            reason = self.reason,
            agent = self.agent_id,
            attempt = self.attempt_id,
            turn = self.turn_id.as_deref().unwrap_or("none"),
            source = self.source_message_id.as_deref().unwrap_or("none")
        )
    }
}
#[derive(Debug, Clone, serde::Serialize)]
pub(crate) struct InputWindowRequest {
    pub selector: InputWindowSelector,
    pub limit: usize,
}
#[derive(Debug, Clone, serde::Serialize)]
pub(crate) struct InputEvidenceLoadRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub query: Option<crate::runtime::resident_input_evidence::InputQueryRead>,
    pub windows: Vec<InputWindowRequest>,
    /// Exact accepted input, current binding and validated recovery IDs from the
    /// owner, not arbitrary refs discovered in message body text.
    pub mandatory_roots: BTreeSet<Key>,
    /// Explicit planner preparation, never an ordinary lookup fallback.
    pub interrupted_sources: BTreeSet<String>,
    /// Named completion projection heads; owning input paths remain strict.
    pub selected_completion_brief_ids: BTreeSet<String>,
    pub record_limit: usize,
    pub byte_limit: usize,
}
impl InputEvidenceLoadRequest {
    pub(crate) fn borrowed(&self) -> InputEvidenceLoadRequestView<'_> {
        InputEvidenceLoadRequestView {
            query: self.query.as_ref(),
            windows: &self.windows,
            mandatory_roots: Cow::Borrowed(&self.mandatory_roots),
            interrupted_sources: &self.interrupted_sources,
            selected_completion_brief_ids: Cow::Borrowed(&self.selected_completion_brief_ids),
            record_limit: self.record_limit,
            byte_limit: self.byte_limit,
        }
    }

    pub(crate) fn contains_root(&self, family: Family, id: &str) -> bool {
        self.mandatory_roots
            .iter()
            .any(|key| key.family == family && key.id == id)
    }

    pub(crate) fn insert_admitted_root(&mut self, family: Family, id: &str) -> Result<()> {
        if self.contains_root(family, id) {
            return Ok(());
        }
        self.mandatory_roots.insert(Key::new(family, id));
        Ok(())
    }

    /// The source borrows a stable owner selection for insertion.
    pub(crate) fn extend_admitted_roots<'a, I>(&mut self, roots: impl Fn() -> I) -> Result<()>
    where
        I: Iterator<Item = (Family, &'a str)>,
    {
        for (family, id) in roots() {
            if !self.contains_root(family, id) {
                self.mandatory_roots.insert(Key::new(family, id));
            }
        }
        Ok(())
    }
}

/// Preparation expands roots, not the caller's frozen policy or query selector.
pub(crate) struct InputEvidenceLoadRequestView<'a> {
    query: Option<&'a crate::runtime::resident_input_evidence::InputQueryRead>,
    windows: &'a [InputWindowRequest],
    mandatory_roots: Cow<'a, BTreeSet<Key>>,
    interrupted_sources: &'a BTreeSet<String>,
    selected_completion_brief_ids: Cow<'a, BTreeSet<String>>,
    pub(crate) record_limit: usize,
    pub(crate) byte_limit: usize,
}

impl InputEvidenceLoadRequestView<'_> {
    pub(crate) fn insert_admitted_root(&mut self, family: Family, id: &str) -> Result<()> {
        if self
            .mandatory_roots
            .iter()
            .any(|key| key.family == family && key.id == id)
        {
            return Ok(());
        }
        self.mandatory_roots.to_mut().insert(Key::new(family, id));
        Ok(())
    }

    pub(crate) fn insert_admitted_completion_brief(&mut self, id: &str) -> Result<()> {
        if self.selected_completion_brief_ids.contains(id) {
            return Ok(());
        }
        self.selected_completion_brief_ids
            .to_mut()
            .insert(id.into());
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub(crate) struct InputEvidenceCurrentSnapshot {
    pub facts: ContextScopeFacts,
    pub resident: ResidentInputEvidence,
}
#[derive(Debug, Clone)]
pub(crate) enum InputEvidenceBootstrapSnapshot {
    Current(InputEvidenceCurrentSnapshot),
    Retired {
        requested_scope: InputEvidenceScope,
        current_identity: Option<AgentIdentityRecord>,
    },
}

/// Full records are accepted only at the canonical SQL writer seam and are not
/// retained by the resident Tool domain.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum CanonicalInputEvidence {
    Message(MessageEnvelope),
    Turn(TurnRecord),
    ToolExecution(ToolExecutionRecord),
    Brief(BriefRecord),
    Transcript(TranscriptEntry),
    Attempt(ExecutionAttempt),
    Outcome(ExecutionOutcomeRecord),
    WorkExecution {
        work_item_id: String,
        record: WorkItemExecutionRecord,
    },
}
impl CanonicalInputEvidence {
    pub(super) fn key(&self) -> Key {
        match self {
            Self::Message(x) => Key::new(Family::Message, &x.id),
            Self::Turn(x) => Key::new(Family::Turn, &x.turn_id),
            Self::ToolExecution(x) => Key::new(Family::ToolExecution, &x.id),
            Self::Brief(x) => Key::new(Family::Brief, &x.id),
            Self::Transcript(x) => Key::new(Family::Transcript, &x.id),
            Self::Attempt(x) => Key::new(Family::Attempt, &x.attempt_id),
            Self::Outcome(x) => Key::new(Family::Outcome, &x.outcome_id),
            Self::WorkExecution { work_item_id, .. } => {
                Key::new(Family::WorkExecution, work_item_id)
            }
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Fingerprint {
    content_hash: Option<String>,
    sequence: Option<u64>,
    turn_index: Option<u64>,
    created_at: String,
    owner_kind: Option<String>,
    owner_id: Option<String>,
    revision_marker: String,
    payload_bytes: usize,
    related_turn_id: Option<String>,
    /// Fixed non-Tool rows without a canonical hash need this separate body
    /// proof. Ordinary metadata reads never load that body.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    frozen_payload_digest: Option<String>,
}
impl Fingerprint {
    fn same_metadata(&self, other: &Self) -> bool {
        let mut left = self.clone();
        let mut right = other.clone();
        left.frozen_payload_digest = None;
        right.frozen_payload_digest = None;
        left == right
    }
}
#[derive(Debug, Clone)]
struct Binding {
    seed_id: Option<String>,
}
/// Called once by v84 after the same-release v82/v83, under the migration lease. It
/// freezes IDs and canonical metadata. Selected non-Tool bodies without a
/// canonical content_hash are hashed; optional tool bodies/stdout are not read.
pub(super) fn capture_input_evidence_upgrade_tx(
    tx: &Transaction<'_>,
    at: DateTime<Utc>,
) -> Result<()> {
    let exists: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM runtime_metadata WHERE key=?1)",
        [BOUNDARY_KEY],
        |row| row.get(0),
    )?;
    if exists {
        return Ok(());
    }
    let seeds = {
        let mut s =
            tx.prepare("SELECT seed_id,agent_id FROM episode_continuity_seeds ORDER BY seed_id")?;
        let rows = s.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    for (seed, agent_id) in seeds {
        tx.execute_batch("SAVEPOINT input_evidence_seed_capture")?;
        // One unprovable historical seed degrades behind its own auditable
        // record instead of aborting the whole migration (#4694). The
        // savepoint drops that seed's partial writes so it leaves no qualified
        // conclusion behind; every other failure stays fatal.
        if let Err(error) = capture_input_evidence_seed_tx(tx, &seed, "upgrade", true) {
            let unprovable = match error.downcast_ref::<InputEvidenceSnapshotError>() {
                Some(InputEvidenceSnapshotError::UnprovableAttemptTurn(unprovable)) => {
                    unprovable.clone()
                }
                _ => {
                    return Err(error.context(format!(
                        "capture upgrade input evidence for agent {agent_id} seed {seed}"
                    )))
                }
            };
            tx.execute_batch(
                "ROLLBACK TO input_evidence_seed_capture;
                 RELEASE input_evidence_seed_capture;",
            )?;
            record_degraded_seed_tx(tx, &seed, &agent_id, &unprovable, at)?;
            tracing::warn!(
                agent_id = %agent_id,
                seed_id = %seed,
                attempt_id = %unprovable.attempt_id,
                turn_id = unprovable.turn_id.as_deref().unwrap_or("none"),
                source_message_id = unprovable.source_message_id.as_deref().unwrap_or("none"),
                reason = unprovable.reason,
                "degraded unprovable input evidence seed at upgrade"
            );
            continue;
        }
        tx.execute_batch("RELEASE input_evidence_seed_capture")?;
    }
    tx.execute(
        "INSERT INTO runtime_metadata(key,value,created_at,updated_at) VALUES(?1,'1',?2,?2)",
        params![BOUNDARY_KEY, at.to_rfc3339()],
    )?;
    Ok(())
}

const DEGRADED_SEED_KEY_PREFIX: &str = "input_evidence/v1/degraded_seed/";

/// Auditable record for a seed the upgrade degraded because a historical
/// Attempt could not prove its Turn closure. Deliberately does not derive or
/// backfill `turn_records`: operators recover such nodes through an explicit,
/// documented preparation step, and this record only preserves attribution.
fn record_degraded_seed_tx(
    tx: &Transaction<'_>,
    seed_id: &str,
    agent_id: &str,
    unprovable: &UnprovableAttemptTurn,
    at: DateTime<Utc>,
) -> Result<()> {
    #[derive(Serialize)]
    struct DegradedSeedRecord<'a> {
        seed_id: &'a str,
        agent_id: &'a str,
        attempt_id: &'a str,
        turn_id: Option<&'a str>,
        source_message_id: Option<&'a str>,
        reason: &'a str,
        captured_at: &'a str,
    }
    let captured_at = at.to_rfc3339();
    let value = serde_json::to_string(&DegradedSeedRecord {
        seed_id,
        agent_id,
        attempt_id: &unprovable.attempt_id,
        turn_id: unprovable.turn_id.as_deref(),
        source_message_id: unprovable.source_message_id.as_deref(),
        reason: unprovable.reason,
        captured_at: &captured_at,
    })?;
    tx.execute(
        "INSERT INTO runtime_metadata(key,value,created_at,updated_at) VALUES(?1,?2,?3,?3)",
        params![
            format!("{DEGRADED_SEED_KEY_PREFIX}{seed_id}"),
            value,
            captured_at
        ],
    )?;
    Ok(())
}
/// Current upgrade accepts only the original mandatory checkpoint, not a
/// recovery overlay or optional historical Message.
pub(in crate::runtime_db) fn validate_fixed_upgrade_message_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    seed: &str,
    id: &str,
) -> Result<()> {
    let mut statement = tx.prepare(
        "SELECT e.fingerprint_json FROM input_evidence_eligibility e
         JOIN input_evidence_captures c ON c.seed_id=e.seed_id AND c.capture_phase=e.capture_phase
         WHERE e.seed_id=?1 AND e.capture_phase='upgrade' AND e.family='message'
           AND e.record_id=?2 AND e.mandatory=1 AND c.policy_version=1",
    )?;
    let mut rows = statement.query(params![seed, id])?;
    let row = rows
        .next()?
        .context("Current upgrade mandatory Message is absent")?;
    let frozen = row.get_ref(0)?.as_str()?;

    let frozen: Fingerprint = serde_json::from_str(frozen)?;
    let key = Key::new(Family::Message, id);
    let current = fingerprint_on(tx, &scope.agent_id, &key)?
        .context("Current upgrade Message metadata is absent")?;
    ensure!(
        frozen.same_metadata(&current),
        "Current upgrade Message metadata changed"
    );
    let digest = bounded_body_digest(tx, &scope.agent_id, &key, &current)?;
    validate_canonical_payload_digest(scope, &key, &current, &digest)?;
    if requires_frozen_body_digest(&key, &current) {
        ensure!(
            frozen.frozen_payload_digest.as_deref() == Some(digest.as_str()),
            "Current upgrade Message fixed body changed"
        );
    }
    Ok(())
}

/// Explicit legacy seed creation/import only. A Fresh binding has no seed and
/// cannot call this actor. First State import extends mandatory closure only;
/// its optional window remains the fixed upgrade/explicit legacy boundary.
pub(super) fn capture_input_evidence_seed_tx(
    tx: &Transaction<'_>,
    seed_id: &str,
    phase: &str,
    include_tails: bool,
) -> Result<()> {
    ensure!(
        matches!(phase, "upgrade" | "first_import" | "legacy_import"),
        "invalid qualification phase"
    );
    let installed:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='input_evidence_eligibility')",[],|r|r.get(0))?;
    if !installed {
        return Ok(());
    }
    let captured:Option<(i64,bool)>=tx.query_row("SELECT policy_version,includes_tails FROM input_evidence_captures WHERE seed_id=?1 AND capture_phase=?2",params![seed_id,phase],|r|Ok((r.get(0)?,r.get(1)?))).optional()?;
    if let Some((policy, tails)) = captured {
        ensure!(
            policy == INPUT_EVIDENCE_POLICY && tails == include_tails,
            "qualification checkpoint policy mismatch"
        );
        return Ok(());
    }
    ensure!(
        phase != "first_import" || !include_tails,
        "first import cannot extend optional history eligibility"
    );
    let (agent_id, roots_json): (String, String) = if phase == "first_import" {
        tx.query_row("SELECT s.agent_id,i.roots_json FROM episode_continuity_seeds s JOIN episode_continuity_imports i USING(seed_id) WHERE s.seed_id=?1",[seed_id],|r|Ok((r.get(0)?,r.get(1)?)))?
    } else {
        tx.query_row(
            "SELECT agent_id,roots_json FROM episode_continuity_seeds WHERE seed_id=?1",
            [seed_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?
    };

    let roots: serde_json::Value = serde_json::from_str(&roots_json)?;
    // Released partial schemas can legitimately lack a historical table. Freeze
    // that checkpoint's absence; normal preparation and later actors stay strict.
    let captured_tables = if phase == "upgrade" {
        let mut statement = tx.prepare("SELECT name FROM sqlite_master WHERE type='table'")?;
        let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
        Some(rows.collect::<rusqlite::Result<BTreeSet<_>>>()?)
    } else {
        None
    };
    let window_keys = |selector: &InputWindowSelector, limit: usize| {
        let family = window_query(selector).0;
        if captured_tables
            .as_ref()
            .is_some_and(|tables| !tables.contains(table(family).0))
        {
            Ok(Vec::new())
        } else {
            raw_window_keys(tx, &agent_id, selector, limit)
        }
    };
    let mut mandatory = BTreeSet::new();
    let mut mandatory_bytes = 0usize;
    if let Some(records) = roots
        .get("record_digests")
        .and_then(serde_json::Value::as_object)
    {
        for reference in records.keys() {
            if let Some((family, id)) = reference.split_once(':') {
                if let Ok(family) = Family::from_str(family) {
                    extend_metadata_selection(
                        &mut mandatory,
                        &mut mandatory_bytes,
                        [Key::new(family, id)],
                    )?;
                }
            }
        }
    }
    let mut selected = mandatory.clone();
    let mut selected_bytes = mandatory_bytes;
    if include_tails {
        extend_metadata_selection(
            &mut selected,
            &mut selected_bytes,
            window_keys(&InputWindowSelector::GlobalTurns, LEGACY_INPUT_WINDOW)?,
        )?;
        for selector in [
            InputWindowSelector::RecentBriefs,
            InputWindowSelector::RecentTools,
            InputWindowSelector::RecentTranscript,
            InputWindowSelector::TrustedOperator,
        ] {
            extend_metadata_selection(
                &mut selected,
                &mut selected_bytes,
                window_keys(
                    &selector,
                    if selector == InputWindowSelector::TrustedOperator {
                        1
                    } else {
                        LEGACY_INPUT_WINDOW
                    },
                )?,
            )?;
        }
        let mut owners = BTreeSet::new();
        if let Some(ids) = roots
            .get("work_item_ids")
            .and_then(serde_json::Value::as_array)
        {
            for id in ids.iter().filter_map(serde_json::Value::as_str) {
                owners.insert(id.to_owned());
            }
        }
        for id in owners {
            extend_metadata_selection(
                &mut selected,
                &mut selected_bytes,
                window_keys(
                    &InputWindowSelector::OwnerTurns {
                        owner: TurnOwner::WorkItem { work_item_id: id },
                    },
                    LEGACY_INPUT_WINDOW,
                )?,
            )?;
        }
        extend_metadata_selection(
            &mut selected,
            &mut selected_bytes,
            window_keys(
                &InputWindowSelector::OwnerTurns {
                    owner: TurnOwner::AgentLifecycle {
                        agent_id: agent_id.clone(),
                    },
                },
                LEGACY_INPUT_WINDOW,
            )?,
        )?;
    }
    let root_work_ids = roots
        .get("work_item_ids")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(serde_json::Value::as_str)
        .map(str::to_owned)
        .collect();
    let (work_keys, execution_work_digest, execution_work_count, execution_work_bytes) =
        execution_work::capture_seed_tx(tx, seed_id, phase, &agent_id, &mandatory, &root_work_ids)?;
    selected.extend(work_keys);
    if !captured_tables
        .as_ref()
        .is_some_and(|tables| !tables.contains("execution_protocol_attempts"))
    {
        let execution_keys =
            execution::fixed_required_body_keys_tx(tx, seed_id, &agent_id, &mandatory)?;
        extend_metadata_selection(
            &mut selected,
            &mut selected_bytes,
            execution_keys.iter().cloned(),
        )?;
        extend_metadata_selection(&mut mandatory, &mut mandatory_bytes, execution_keys)?;
    }
    let selected = metadata_closure(tx, &agent_id, selected, captured_tables.as_ref())?;
    let selected_count = selected.len();
    let mut bytes = 0usize;
    let mut manifest = Vec::new();
    for key in selected {
        if captured_tables
            .as_ref()
            .is_some_and(|tables| !tables.contains(table(key.family).0))
        {
            continue;
        }
        let Some(mut fingerprint) = fingerprint_on(tx, &agent_id, &key)? else {
            continue;
        };
        let fixed_payload = if requires_frozen_body_digest(&key, &fingerprint) {
            let payload = payload_on(tx, &agent_id, &key)?.context("fixed input disappeared")?;
            fingerprint.frozen_payload_digest = Some(bytes_digest(payload.as_bytes()));
            Some(payload)
        } else {
            None
        };
        let attempt_proof_json = if key.family == Family::Attempt {
            let payload = fixed_payload
                .as_deref()
                .context("fixed Attempt digest body missing")?;
            let attempt: ExecutionAttempt = serde_json::from_str(payload)?;
            Some(serde_json::to_string(&attempt_turn::capture(
                tx, seed_id, phase, &attempt,
            )?)?)
        } else {
            None
        };
        let json = serde_json::to_string(&fingerprint)?;
        bytes = bytes
            .saturating_add(json.len())
            .saturating_add(attempt_proof_json.as_ref().map_or(0, String::len));

        tx.execute("INSERT INTO input_evidence_eligibility(seed_id,capture_phase,family,record_id,fingerprint_json,mandatory) VALUES(?1,?2,?3,?4,?5,?6) ON CONFLICT DO NOTHING",params![seed_id,phase,key.family.as_str(),key.id,json,mandatory.contains(&key)])?;
        let actual:String=tx.query_row("SELECT fingerprint_json FROM input_evidence_eligibility WHERE seed_id=?1 AND capture_phase=?2 AND family=?3 AND record_id=?4",params![seed_id,phase,key.family.as_str(),key.id],|r|r.get(0))?;
        ensure!(
            actual == json,
            "fixed evidence eligibility write/readback mismatch"
        );
        manifest.push((key, json, attempt_proof_json));
    }
    let (execution_digest, _, _) = execution::capture_sources_tx(
        tx,
        seed_id,
        phase,
        &agent_id,
        &mandatory,
        selected_count.saturating_add(execution_work_count),
        bytes.saturating_add(execution_work_bytes),
    )?;
    tx.execute("INSERT INTO input_evidence_captures(seed_id,capture_phase,policy_version,includes_tails,metadata_digest) VALUES(?1,?2,?3,?4,?5)",params![seed_id,phase,INPUT_EVIDENCE_POLICY,include_tails,bytes_digest(&serde_json::to_vec(&(manifest,execution_digest,execution_work_digest))?)])?;
    Ok(())
}

/// The exact same SQL transaction writes canonical evidence and registers its
/// actual readback. Neither command arguments nor notifications qualify data.
pub(crate) fn register_committed_input_evidence_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    records: &[CanonicalInputEvidence],
) -> Result<CommittedInputEvidenceDelta> {
    register_committed_input_evidence_inner_tx(tx, scope, records, None, InputWrite::Expand)
}

/// An existing append replays the original SQL readback, not a new evidence write.
pub(super) fn replay_committed_input_append_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    record: &CanonicalInputEvidence,
) -> Result<CommittedInputEvidenceDelta> {
    ensure!(matches!(
        record,
        CanonicalInputEvidence::Message(_) | CanonicalInputEvidence::Transcript(_)
    ));
    register_committed_input_evidence_inner_tx(
        tx,
        scope,
        std::slice::from_ref(record),
        None,
        InputWrite::Replay,
    )
}

/// Minted before the original typed cleanup writes. It authorizes only its
/// qualified admission roots and finite derived terminal footprint.
pub(crate) struct ExistingAdmissionInputProof {
    scope: InputEvidenceScope,
    allowed: BTreeSet<Key>,
    derived: BTreeSet<Key>,
    derived_work_owners: BTreeMap<Key, String>,
    derived_task_messages: BTreeMap<Key, task_cleanup::DerivedTaskMessage>,
}
impl ExistingAdmissionInputProof {
    pub(crate) fn prepare_tx(
        tx: &Transaction<'_>,
        scope: &InputEvidenceScope,
        roots: BTreeSet<Key>,
        derived: BTreeSet<Key>,
    ) -> Result<Self> {
        require_original_input_recovery_scope(tx, scope)?;
        Self::prepare_qualified_roots_tx(tx, scope, roots, derived)
    }

    pub(crate) fn prepare_with_scope_read_tx(
        tx: &Transaction<'_>,
        scope: &InputEvidenceScope,
        roots: BTreeSet<Key>,
        derived: BTreeSet<Key>,
        read: &ContextScopeRead<'_>,
    ) -> Result<Self> {
        read.validate(tx, scope)?;
        validate_original_input_recovery_scope(read.facts(), scope)?;
        Self::prepare_qualified_roots_tx(tx, scope, roots, derived)
    }

    fn prepare_qualified_roots_tx(
        tx: &Transaction<'_>,
        scope: &InputEvidenceScope,
        roots: BTreeSet<Key>,
        derived: BTreeSet<Key>,
    ) -> Result<Self> {
        ensure!(
            derived.is_empty() || !roots.is_empty(),
            "cleanup derives evidence without an admitted root"
        );

        for key in &roots {
            ensure!(
                fingerprint_on(tx, &scope.agent_id, key)?.is_some(),
                "cleanup admission root is missing"
            );
            validate_existing_input_evidence_inner_tx(tx, scope, key)?;
        }
        for key in &derived {
            // An existing ID is still subject to exact original qualification.
            validate_existing_input_evidence_inner_tx(tx, scope, key)?;
        }
        Ok(Self {
            scope: scope.clone(),
            allowed: roots.union(&derived).cloned().collect(),
            derived,
            derived_work_owners: BTreeMap::new(),
            derived_task_messages: BTreeMap::new(),
        })
    }
    /// The same original transaction observed these qualified Work bodies
    /// before business SQL. This grants only their exact Brief/Tool footprint.
    pub(crate) fn prepare_from_work_tx(
        tx: &Transaction<'_>,
        work: &super::work_snapshot::WorkWriteProof,
        roots: BTreeSet<Key>,
        derived: BTreeMap<Key, String>,
    ) -> Result<Self> {
        ensure!(
            !roots.is_empty() || !derived.is_empty(),
            "cleanup has no existing admission"
        );

        let _metadata_bytes = roots
            .iter()
            .map(|key| key.id.len())
            .chain(
                derived
                    .iter()
                    .map(|(key, owner)| key.id.len().saturating_add(owner.len())),
            )
            .try_fold(0usize, usize::checked_add)
            .context("Work cleanup footprint size overflow")?;

        let scope = work.scope();
        let admitted = work.admitted_work_ids();
        let mut proof = Self::prepare_tx(tx, scope, roots, BTreeSet::new())?;
        for (key, owner) in &derived {
            ensure!(
                matches!(key.family, Family::Brief | Family::ToolExecution)
                    && !key.id.is_empty()
                    && admitted.contains(owner),
                "derived cleanup input is outside the original Work admission"
            );
            work.validate_admission_tx(tx, owner)?;
            validate_existing_input_evidence_inner_tx(tx, scope, key)?;
            if key.family == Family::ToolExecution {
                // Retrying an original Work cleanup must not materialize a
                // Tool's full stdout merely to validate its owner.
                let existing: Option<(Option<String>, Option<String>)> = tx.query_row(
                    "SELECT work_item_id,json_extract(payload_json,'$.work_item_id') FROM tool_executions WHERE agent_id=?1 AND evidence_id=?2",
                    params![scope.agent_id,key.id],
                    |row| Ok((row.get(0)?,row.get(1)?)),
                ).optional()?;
                if let Some((normalized, payload)) = existing {
                    ensure!(
                        normalized.as_deref() == Some(owner.as_str()) && payload == normalized,
                        "existing derived input belongs to another Work"
                    );
                }
            } else if let Some(payload) = payload_on(tx, &scope.agent_id, key)? {
                let existing = decode_canonical_on(tx, &scope.agent_id, key, &payload)?;
                ensure!(
                    canonical_input_work_id(&existing) == Some(owner.as_str()),
                    "existing derived input belongs to another Work"
                );
            }
            proof.allowed.insert(key.clone());
            proof.derived.insert(key.clone());
        }
        proof.derived_work_owners = derived;
        Ok(proof)
    }
    /// Add only the terminal fact of an original admitted execution command,
    /// before that command writes. The initial roots were frozen before cleanup.
    pub(crate) fn allow_execution_recovery_tx(
        &mut self,
        tx: &Transaction<'_>,
        command: &crate::domain::execution_protocol::ExecutionProtocolCommand,
    ) -> Result<()> {
        use crate::domain::execution_protocol::ExecutionProtocolCommand as Command;
        let (attempt_id, outcome_id) = match command {
            Command::Interrupt(x) => (&x.attempt_id, &x.outcome_id),
            Command::RecoverInterruptedTaskResultClaim(x) => (&x.attempt_id, &x.outcome_id),
            Command::RecoverUnadvancedTaskResultClaim(x) => (&x.attempt_id, &x.outcome_id),
            _ => anyhow::bail!("cleanup cannot grant an ordinary execution command"),
        };
        self.validate_scope_tx(tx, &self.scope)?;
        ensure!(
            self.allowed
                .contains(&Key::new(Family::Attempt, attempt_id)),
            "cleanup recovery predecessor was not originally qualified"
        );
        let key = Key::new(Family::Outcome, outcome_id);
        validate_existing_input_evidence_inner_tx(tx, &self.scope, &key)?;
        let mut allowed = self.allowed.clone();
        allowed.insert(key.clone());

        self.allowed = allowed;
        self.derived.insert(key);
        Ok(())
    }
    pub(crate) fn validate_scope_tx(
        &self,
        tx: &Transaction<'_>,
        scope: &InputEvidenceScope,
    ) -> Result<()> {
        ensure!(
            scope == &self.scope,
            "cleanup proof differs from its original namespace"
        );
        require_original_input_recovery_scope(tx, scope)?;
        Ok(())
    }
    pub(crate) fn validate_key_tx(&self, tx: &Transaction<'_>, key: &Key) -> Result<()> {
        self.validate_scope_tx(tx, &self.scope)?;
        ensure!(
            self.allowed.contains(key),
            "input is outside the original cleanup footprint"
        );
        ensure!(
            self.derived.contains(key) || fingerprint_on(tx, &self.scope.agent_id, key)?.is_some(),
            "cleanup cannot recreate a missing admission root"
        );
        validate_existing_input_evidence_inner_tx(tx, &self.scope, key)
    }

    pub(in crate::runtime_db) fn validate_allowed_key_in_scope_tx(
        &self,
        tx: &Transaction<'_>,
        scope: &InputEvidenceScope,
        key: &Key,
    ) -> Result<()> {
        self.validate_scope_tx(tx, scope)?;
        ensure!(
            self.allowed.contains(key),
            "input is outside the original cleanup footprint"
        );
        Ok(())
    }
}

pub(crate) fn register_committed_cleanup_input_evidence_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    records: &[CanonicalInputEvidence],
    proof: &ExistingAdmissionInputProof,
) -> Result<CommittedInputEvidenceDelta> {
    register_committed_input_evidence_inner_tx(tx, scope, records, Some(proof), InputWrite::Expand)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum InputWrite {
    Expand,
    Exact,
    Replay,
}

fn canonical_input_work_id(record: &CanonicalInputEvidence) -> Option<&str> {
    match record {
        CanonicalInputEvidence::Brief(brief) => brief.work_item_id.as_deref(),
        CanonicalInputEvidence::ToolExecution(tool) => tool.work_item_id.as_deref(),
        _ => None,
    }
}

fn committed_input_footprint(
    records: &[CanonicalInputEvidence],
) -> Result<Vec<&CanonicalInputEvidence>> {
    let mut supplied = BTreeMap::new();
    let mut footprint = Vec::new();
    for record in records {
        let key = record.key();
        if let Some(previous) = supplied.get(&key) {
            ensure!(
                *previous == record,
                "conflicting committed input evidence for the same key"
            );
        } else {
            supplied.insert(key, record);
            footprint.push(record);
        }
    }
    Ok(footprint)
}

fn register_committed_input_evidence_inner_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    records: &[CanonicalInputEvidence],
    cleanup: Option<&ExistingAdmissionInputProof>,
    write: InputWrite,
) -> Result<CommittedInputEvidenceDelta> {
    let replay_append = write == InputWrite::Replay;
    if let Some(proof) = cleanup {
        proof.validate_scope_tx(tx, scope)?;
        ensure!(
            records
                .iter()
                .all(|record| proof.allowed.contains(&record.key())),
            "committed facts exceed the original cleanup footprint"
        );
    } else {
        require_current_scope(tx, scope)?;
    }
    let footprint = committed_input_footprint(records)?;
    let binding = binding_on(tx, scope)?;
    let supplied_keys = footprint
        .iter()
        .map(|record| record.key())
        .collect::<BTreeSet<_>>();
    let mut actual_records = footprint
        .into_iter()
        .map(std::borrow::Cow::Borrowed)
        .collect::<Vec<_>>();
    let projections = if write == InputWrite::Expand {
        affected_projection_keys_tx(tx, scope, records)?
    } else {
        BTreeSet::new()
    };
    for key in projections {
        if supplied_keys.contains(&key) {
            continue;
        }
        // Refreshing projection metadata never grants a previously unqualified
        // canonical record membership in this incarnation.
        if is_existing_member_on(tx, scope, &binding, &key)? {
            let payload = payload_on(tx, &scope.agent_id, &key)?
                .context("qualified related projection canonical row disappeared")?;
            actual_records.push(std::borrow::Cow::Owned(decode_canonical_on(
                tx,
                &scope.agent_id,
                &key,
                &payload,
            )?));
        }
    }
    let mut verified_records = Vec::new();
    let mut new_turns = BTreeSet::new();
    for supplied in &actual_records {
        let supplied = supplied.as_ref();
        let key = supplied.key();
        let payload = payload_on(tx, &scope.agent_id, &key)?
            .context("committed input evidence is missing")?;
        let actual = decode_canonical_on(tx, &scope.agent_id, &key, &payload)?;
        ensure!(
            &actual == supplied,
            "input evidence commit differs from canonical SQL readback"
        );
        if let Some(owner) = cleanup.and_then(|proof| proof.derived_work_owners.get(&key)) {
            ensure!(
                canonical_input_work_id(&actual) == Some(owner.as_str()),
                "committed derived input differs from its original Work admission"
            );
        }
        if let Some(proof) = cleanup {
            proof.validate_derived_task_message_tx(tx, &actual)?;
        }
        let fingerprint = fingerprint_on(tx, &scope.agent_id, &key)?
            .context("committed evidence metadata disappeared")?;
        let digest = bytes_digest(payload.as_bytes());
        if let Some(hash) = fingerprint.content_hash.as_deref() {
            ensure!(
                hash == super::evidence::content_hash(&payload),
                "evidence normalized content_hash differs from actual payload"
            )
        }
        let (revision, was_present) = if replay_append {
            validate_existing_input_evidence_inner_tx(tx, scope, &key)?;
            let revision = canonical_input::revision_on(tx, scope, &key)?
                .ok_or_else(|| InputEvidenceSnapshotError::needs_preparation(scope, &key.id))?;
            (revision, true)
        } else {
            canonical_input::write_tx(tx, scope, &key)?
        };
        if !was_present
            && matches!(&actual, CanonicalInputEvidence::Turn(turn) if turn.current_work_item_id.is_some())
        {
            new_turns.insert(key.id.clone());
        }
        verified_records.push((key, revision, digest, fingerprint, actual));
    }
    // Both endpoints of an Attempt → Turn edge may be new in this batch.
    // Derive edges only after every canonical ownership write is visible.
    let mut final_records = BTreeMap::new();
    for (key, revision, digest, fingerprint, actual) in verified_records {
        let attempt_turn_proof = match &actual {
            CanonicalInputEvidence::Attempt(attempt) => {
                Some(attempt_turn::for_current(tx, scope, &binding, attempt)?)
            }
            _ => None,
        };
        let record = prepare_record_on(tx, &scope.agent_id, &key, Some(actual))?;
        final_records.insert(
            key.clone(),
            Arc::new(qualified(
                scope,
                key,
                revision,
                digest,
                fingerprint,
                record,
                attempt_turn_proof,
            )?),
        );
    }
    let mut message_turn_keys = BTreeMap::new();
    for record in final_records.values() {
        if let PreparedInputEvidence::Message(message) = &record.record {
            message_turn_keys.insert(
                message.id.clone(),
                present_input_turn_on(tx, scope, &message.id)?,
            );
        }
    }
    // Prepare new work-owned Turns for the resident owner history window.
    // A newly registered Turn ID can already have qualified Transcript relations.
    let turn_transcript_keys = qualified_turn_transcript_keys(tx, scope, new_turns.iter())?;
    let mut replay_source_absences = BTreeMap::new();
    for record in final_records.values() {
        if let Some(proof) = replay_source_absence_tx(tx, scope, record)? {
            replay_source_absences.insert(record.locator.key.id.clone(), proof);
        }
    }
    if !replay_append && !final_records.is_empty() {
        bump_input_evidence_mutation_tx(tx, &scope.agent_id, u64::try_from(final_records.len())?)?;
    }
    Ok(CommittedInputEvidenceDelta {
        query_advance: None,
        output_recall_invalidation: None,
        execution: if replay_append {
            Default::default()
        } else {
            execution::register_tx(tx, scope, &binding, records)?
        },
        records: final_records.into_values().collect(),
        removals: Vec::new(),
        replay_source_absences,
        turn_transcript_keys,
        message_turn_keys,
    })
}

/// Exact surviving projection keys touched by the caller's original transaction,
/// e.g. retention removal. This refreshes only existing scope membership; passing
/// a canonical record directly would instead represent an actual writer grant.
pub(crate) fn refresh_related_input_evidence_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    keys: &[Key],
) -> Result<CommittedInputEvidenceDelta> {
    require_current_scope(tx, scope)?;
    let binding = binding_on(tx, scope)?;
    let mut selected = BTreeSet::new();
    let mut bytes = 0usize;
    extend_metadata_selection(&mut selected, &mut bytes, keys.iter().cloned())?;
    let mut records = Vec::new();
    for key in selected {
        ensure!(
            matches!(key.family, Family::Message | Family::Turn),
            "related projection refresh only accepts Message/Turn keys"
        );
        if is_existing_member_on(tx, scope, &binding, &key)? {
            let payload = payload_on(tx, &scope.agent_id, &key)?
                .context("qualified related projection canonical row disappeared")?;
            records.push(decode_canonical_on(tx, &scope.agent_id, &key, &payload)?);
        }
    }
    register_committed_input_evidence_tx(tx, scope, &records)
}
fn is_existing_member_on(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    _binding: &Binding,
    key: &Key,
) -> Result<bool> {
    Ok(canonical_input::revision_on(tx, scope, key)?.is_some()
        && canonical_input::prune_revision_on(tx, scope, key)?.is_none())
}

/// A startup cleanup can advance only a record already in the current scope;
/// rewriting same-name historical rows is not a grant to a Fresh successor.
pub(crate) fn existing_input_evidence_member_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    key: &Key,
) -> Result<bool> {
    require_current_scope(tx, scope)?;
    is_existing_member_on(tx, scope, &binding_on(tx, scope)?, key)
}

/// Original exclusive startup cleanup retains only fixed/current members of
/// the same non-deleted incarnation. It never enables ordinary activation.
pub(crate) fn existing_cleanup_input_evidence_member_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    key: &Key,
) -> Result<bool> {
    require_original_input_recovery_scope(tx, scope)?;
    is_existing_member_on(tx, scope, &binding_on(tx, scope)?, key)
}

pub(crate) fn existing_cleanup_input_evidence_member_with_scope_read_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    key: &Key,
    read: &ContextScopeRead<'_>,
) -> Result<bool> {
    read.validate(tx, scope)?;
    validate_original_input_recovery_scope(read.facts(), scope)?;
    is_existing_member_on(tx, scope, &binding_on(tx, scope)?, key)
}

pub(crate) fn locator_matches_canonical_tx(
    tx: &Transaction<'_>,
    locator: &EvidenceLocator,
) -> Result<bool> {
    require_current_scope(tx, &locator.scope)?;
    Ok(
        canonical_input::revision_on(tx, &locator.scope, &locator.key)? == Some(locator.revision)
            && canonical_input::prune_revision_on(tx, &locator.scope, &locator.key)?.is_none(),
    )
}

/// Validate an existing row before any scoped rewrite or append retry in
/// white-box fixtures. Production writers enforce ownership directly in SQL
/// at the canonical write boundary.
#[cfg(test)]
pub(crate) fn validate_existing_input_evidence_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    key: &Key,
) -> Result<()> {
    require_current_scope(tx, scope)?;
    validate_existing_input_evidence_inner_tx(tx, scope, key)
}

/// Validate that a referenced canonical evidence row exists, is not pruned,
/// and is owned by `scope` (`input_evidence_revision > 0`).
pub(crate) fn require_existing_owned_input_evidence_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    key: &Key,
) -> Result<()> {
    require_current_scope(tx, scope)?;
    require_existing_owned_input_evidence_inner_tx(tx, scope, key)
}

pub(crate) fn require_existing_owned_input_evidence_inner_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    key: &Key,
) -> Result<()> {
    ensure!(
        canonical_input::prune_revision_on(tx, scope, key)?.is_none(),
        "scoped writer cannot reuse a pruned evidence ID"
    );
    let (table, id) = table(key.family);
    let owner: Option<(String, Option<u64>, Option<u64>)> = tx
        .query_row(
            &format!(
                "SELECT agent_id,identity_incarnation,input_evidence_revision
                 FROM {table} WHERE {id}=?1"
            ),
            [&key.id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    let Some((agent, incarnation, revision)) = owner else {
        anyhow::bail!(
            "referenced canonical InputEvidence {:?} is missing for agent={}",
            key,
            scope.agent_id
        );
    };
    ensure!(
        agent == scope.agent_id,
        "existing evidence ID belongs to another agent"
    );
    let Some(incarnation) = incarnation else {
        return Err(InputEvidenceSnapshotError::needs_preparation(scope, &key.id).into());
    };
    ensure!(
        incarnation == scope.identity_incarnation && revision.is_some_and(|rev| rev > 0),
        "existing evidence ID is not owned by this incarnation"
    );
    Ok(())
}
pub(in crate::runtime_db) fn validate_existing_input_evidence_inner_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    key: &Key,
) -> Result<()> {
    // The tombstone is authoritative even after retention removed the body.
    // An absent canonical row alone does not make this a fresh evidence ID.
    ensure!(
        canonical_input::prune_revision_on(tx, scope, key)?.is_none(),
        "scoped writer cannot reuse a pruned evidence ID"
    );
    let (table, id) = table(key.family);
    let owner: Option<(String, Option<u64>)> = tx
        .query_row(
            &format!("SELECT agent_id,identity_incarnation FROM {table} WHERE {id}=?1"),
            [&key.id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((agent, incarnation)) = owner else {
        return Ok(());
    };
    ensure!(
        agent == scope.agent_id,
        "existing evidence ID belongs to another agent"
    );
    let Some(incarnation) = incarnation else {
        return Err(InputEvidenceSnapshotError::needs_preparation(scope, &key.id).into());
    };
    ensure!(
        incarnation == scope.identity_incarnation,
        "existing evidence ID is not owned by this incarnation"
    );
    Ok(())
}

/// Only the finite typed footprint of the acknowledged writer is inspected.
/// It refreshes existing qualifications; it is never an adoption scan.
fn affected_projection_keys_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    records: &[CanonicalInputEvidence],
) -> Result<BTreeSet<Key>> {
    affected_projection_keys_for_agent_tx(tx, &scope.agent_id, records)
}
fn affected_projection_keys_for_agent_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    records: &[CanonicalInputEvidence],
) -> Result<BTreeSet<Key>> {
    let mut keys = BTreeSet::new();
    let mut bytes = 0usize;
    for record in records {
        let turn_id = match record {
            CanonicalInputEvidence::Message(x) => {
                if let Some(turn) = actual_input_turn_on(tx, agent_id, &x.id)? {
                    extend_metadata_selection(
                        &mut keys,
                        &mut bytes,
                        [Key::new(Family::Turn, turn)],
                    )?;
                }
                // Message.turn_id is only a preallocation/replay hint. Only
                // the canonical assignment proves a Turn relationship.
                None
            }
            CanonicalInputEvidence::Turn(x) => {
                for message_id in &x.input_message_ids {
                    extend_metadata_selection(
                        &mut keys,
                        &mut bytes,
                        [Key::new(Family::Message, message_id)],
                    )?;
                    let assigned:Option<String> = tx.query_row(
                        "SELECT turn_id FROM conversation_input_assignments WHERE agent_id=?1 AND message_id=?2",
                        params![agent_id,message_id],|r|r.get(0)).optional()?;
                    if let Some(turn) = assigned {
                        extend_metadata_selection(
                            &mut keys,
                            &mut bytes,
                            [Key::new(Family::Turn, turn)],
                        )?;
                    }
                }
                Some(x.turn_id.as_str())
            }
            // Transcript membership is attached by the committed child delta;
            // the append does not change the owning Turn or its revision.
            CanonicalInputEvidence::Transcript(_) => None,
            CanonicalInputEvidence::ToolExecution(x) => x.turn_id.as_deref(),
            CanonicalInputEvidence::Brief(x) => x.turn_id.as_deref(),
            _ => None,
        };
        if let Some(turn) = turn_id {
            extend_metadata_selection(&mut keys, &mut bytes, [Key::new(Family::Turn, turn)])?;
        }
    }
    let mut related = keys.clone();
    related.extend(
        records
            .iter()
            .map(CanonicalInputEvidence::key)
            .filter(|key| matches!(key.family, Family::Message | Family::Turn)),
    );
    for key in related {
        let path = if key.family == Family::Message {
            "$.source_message_id"
        } else if key.family == Family::Turn {
            "$.turn_id"
        } else {
            continue;
        };
        let mut statement=tx.prepare(&format!("SELECT attempt_id FROM execution_protocol_attempts WHERE agent_id=?1 AND json_extract(payload_json,'{path}')=?2 ORDER BY attempt_id"))?;
        let attempts = statement
            .query_map(params![agent_id, key.id], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for id in attempts {
            extend_metadata_selection(&mut keys, &mut bytes, [Key::new(Family::Attempt, id)])?;
        }
    }
    Ok(keys)
}
/// Bootstrap only: selected legacy IDs already
/// belong to the frozen eligibility set. This never extends that set by scanning
/// current agent history and never rewrites canonical payloads.
pub(crate) fn prepare_input_evidence_snapshot_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    request: &InputEvidenceLoadRequest,
) -> Result<InputEvidenceBootstrapSnapshot> {
    snapshot_tx(
        tx,
        scope,
        request,
        crate::runtime::versioned_domain::ScopeLiveness::ActiveOnly,
        None,
        prepare_attribution::Source::Bootstrap,
    )
}
/// A fresh coherent read transaction, requiring previously prepared membership.
#[cfg(test)]
pub(crate) fn load_input_evidence_snapshot_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    request: &InputEvidenceLoadRequest,
) -> Result<InputEvidenceBootstrapSnapshot> {
    snapshot_tx(
        tx,
        scope,
        request,
        crate::runtime::versioned_domain::ScopeLiveness::ActiveOnly,
        None,
        prepare_attribution::Source::Bootstrap,
    )
}
/// Only a positive original receipt resolver may prepare a Deleting scope.
/// This reads existing qualification; it cannot adopt an unrelated incarnation.
#[cfg(test)]
pub(crate) fn prepare_original_input_recovery_snapshot_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    request: &InputEvidenceLoadRequest,
) -> Result<InputEvidenceBootstrapSnapshot> {
    snapshot_tx(
        tx,
        scope,
        request,
        crate::runtime::versioned_domain::ScopeLiveness::ActiveOrDeletingRecovery,
        None,
        prepare_attribution::Source::ValidatedRecovery,
    )
}
pub(crate) fn prepare_input_evidence_with_scope_read_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    request: InputEvidenceLoadRequestView<'_>,
    liveness: crate::runtime::versioned_domain::ScopeLiveness,
    read: ContextScopeRead<'_>,
) -> Result<InputEvidenceBootstrapSnapshot> {
    let source = if liveness.allows_deleting_recovery() {
        prepare_attribution::Source::ValidatedRecovery
    } else {
        prepare_attribution::Source::Generic
    };
    snapshot_request_tx(tx, scope, request, liveness, Some(read), source)
}
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn load_input_evidence_with_scope_read_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    request: InputEvidenceLoadRequestView<'_>,
    liveness: crate::runtime::versioned_domain::ScopeLiveness,
    read: ContextScopeRead<'_>,
) -> Result<InputEvidenceBootstrapSnapshot> {
    load_input_evidence_with_scope_read_for_source_tx(tx, scope, request, liveness, read, None)
}

pub(crate) fn load_input_evidence_with_scope_read_for_source_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    request: InputEvidenceLoadRequestView<'_>,
    liveness: crate::runtime::versioned_domain::ScopeLiveness,
    read: ContextScopeRead<'_>,
    source_override: Option<InputPreparationSource>,
) -> Result<InputEvidenceBootstrapSnapshot> {
    load_input_evidence_incremental_with_scope_read_tx(
        tx,
        scope,
        None,
        request,
        liveness,
        read,
        source_override,
    )
}

pub(crate) fn load_input_evidence_incremental_with_scope_read_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    base_inputs: Option<&ResidentInputEvidence>,
    request: InputEvidenceLoadRequestView<'_>,
    liveness: crate::runtime::versioned_domain::ScopeLiveness,
    read: ContextScopeRead<'_>,
    source_override: Option<InputPreparationSource>,
) -> Result<InputEvidenceBootstrapSnapshot> {
    let source = source_override.unwrap_or_else(|| {
        if liveness.allows_deleting_recovery() {
            prepare_attribution::Source::ValidatedRecovery
        } else {
            prepare_attribution::Source::Generic
        }
    });
    snapshot_inner_with_base_tx(
        tx,
        scope,
        base_inputs,
        request,
        liveness,
        Some(read),
        source,
    )
}

fn snapshot_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    request: &InputEvidenceLoadRequest,
    liveness: crate::runtime::versioned_domain::ScopeLiveness,
    scope_read: Option<ContextScopeRead<'_>>,
    source: prepare_attribution::Source,
) -> Result<InputEvidenceBootstrapSnapshot> {
    snapshot_request_tx(tx, scope, request.borrowed(), liveness, scope_read, source)
}
fn snapshot_request_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    request: InputEvidenceLoadRequestView<'_>,
    liveness: crate::runtime::versioned_domain::ScopeLiveness,
    scope_read: Option<ContextScopeRead<'_>>,
    source: prepare_attribution::Source,
) -> Result<InputEvidenceBootstrapSnapshot> {
    snapshot_inner_with_base_tx(tx, scope, None, request, liveness, scope_read, source)
}
fn snapshot_inner_with_base_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    base_inputs: Option<&ResidentInputEvidence>,
    request: InputEvidenceLoadRequestView<'_>,
    liveness: crate::runtime::versioned_domain::ScopeLiveness,
    scope_read: Option<ContextScopeRead<'_>>,
    source: prepare_attribution::Source,
) -> Result<InputEvidenceBootstrapSnapshot> {
    let decoded = if scope_read.is_none() {
        Some(ContextDurableRead::new(tx, &scope.agent_id).scope_facts()?)
    } else {
        None
    };
    let facts = if let Some(read) = &scope_read {
        read.validate(tx, scope)?;
        read.facts()
    } else {
        decoded.as_ref().expect("original scope decode")
    };
    if !facts.identity.as_ref().is_some_and(|x| {
        x.agent_id == scope.agent_id
            && x.incarnation == scope.identity_incarnation
            && liveness.accepts(x.status)
    }) {
        return Ok(InputEvidenceBootstrapSnapshot::Retired {
            requested_scope: scope.clone(),
            current_identity: match scope_read {
                Some(read) => read.into_facts(tx, scope)?.identity,
                None => decoded.expect("original scope decode").identity,
            },
        });
    }
    let resident = prepare_input_records_inner_tx(
        tx,
        scope,
        base_inputs,
        request,
        scope_read.as_ref(),
        true,
        source,
    )?;
    let facts = match scope_read {
        Some(read) => read.into_facts(tx, scope)?,
        None => decoded.expect("original scope decode"),
    };
    Ok(InputEvidenceBootstrapSnapshot::Current(
        InputEvidenceCurrentSnapshot { facts, resident },
    ))
}

/// A finite read reuses its original scope and does not acquire unrelated live roots.
pub(crate) fn prepare_named_input_evidence_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    request: &InputEvidenceLoadRequest,
    read: &ContextScopeRead<'_>,
) -> Result<ResidentInputEvidence> {
    read.validate(tx, scope)?;
    ensure!(
        request.query.is_none()
            && request.windows.is_empty()
            && request.interrupted_sources.is_empty()
            && request.selected_completion_brief_ids.is_empty(),
        "named input read requires exact roots"
    );
    ensure!(
        read.facts()
            .identity
            .as_ref()
            .is_some_and(|identity| identity.status == AgentRegistryStatus::Active),
        "named input read scope retired"
    );
    prepare_input_records_tx(
        tx,
        scope,
        request.borrowed(),
        Some(read),
        false,
        prepare_attribution::Source::Context,
    )
}

/// Acquires one narrow scheduler `CapturedInputEvidence` cut inside an active
/// `DEFERRED` transaction backed by `VersionedEvidenceCache` (`#6049`, Stage 4),
/// including live protocol frontier roots (`open_attempt_ids` and
/// `nonterminal_work_item_ids`) and optional `RecentBriefs` without mutating or
/// overwriting `AgentSnapshot.input_evidence`.
pub(crate) fn prepare_narrow_scheduler_inputs_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    request: &InputEvidenceLoadRequest,
    read: &ContextScopeRead<'_>,
    budget: &crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger,
) -> Result<crate::runtime::resident_input_evidence::CapturedInputEvidence> {
    read.validate(tx, scope)?;
    ensure!(
        request.query.is_none() && request.selected_completion_brief_ids.is_empty(),
        "narrow scheduler input read cannot request incremental query or completion brief closure"
    );
    ensure!(
        read.facts()
            .identity
            .as_ref()
            .is_some_and(|identity| identity.status == AgentRegistryStatus::Active),
        "narrow scheduler input read scope retired"
    );
    let resident = prepare_input_records_tx(
        tx,
        scope,
        request.borrowed(),
        Some(read),
        true,
        prepare_attribution::Source::Generic,
    )?
    .with_budget(budget.clone())?;
    let mut capture_request = request.clone();
    capture_request.extend_admitted_roots(|| resident.scheduler_execution_roots())?;
    resident.capture_for_request(&capture_request)
}

/// Acquires one bounded root-scoped `CapturedInputEvidence` cut inside an active
/// `DEFERRED` transaction backed by `VersionedEvidenceCache` (`#6049`, Stage 5)
/// without mutating or overwriting `AgentSnapshot.input_evidence`.
pub(crate) fn prepare_scoped_input_roots_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    request: &InputEvidenceLoadRequest,
    liveness: crate::runtime::versioned_domain::ScopeLiveness,
    read: &ContextScopeRead<'_>,
    include_live_execution_roots: bool,
    budget: &crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger,
) -> Result<crate::runtime::resident_input_evidence::CapturedInputEvidence> {
    read.validate(tx, scope)?;
    ensure!(
        request.query.is_none()
            && request.windows.is_empty()
            && request.selected_completion_brief_ids.is_empty(),
        "scoped input root read cannot request incremental query, windows, or completion brief closure"
    );
    ensure!(
        read.facts().identity.as_ref().is_some_and(|identity| {
            identity.agent_id == scope.agent_id
                && identity.incarnation == scope.identity_incarnation
                && liveness.accepts(identity.status)
        }),
        "scoped input root read scope retired"
    );
    let source = if liveness.allows_deleting_recovery() {
        prepare_attribution::Source::ValidatedRecovery
    } else {
        prepare_attribution::Source::Generic
    };
    let resident = prepare_input_records_tx(
        tx,
        scope,
        request.borrowed(),
        Some(read),
        include_live_execution_roots,
        source,
    )?
    .with_budget(budget.clone())?;
    let mut capture_request = request.clone();
    if include_live_execution_roots {
        capture_request.extend_admitted_roots(|| resident.scheduler_execution_roots())?;
    }
    resident.capture_for_request(&capture_request)
}

/// Reads the current durable `input_evidence_birth` cursor for `scope` inside an
/// active `DEFERRED` transaction (`#6049`, Stage 5).
pub(crate) fn read_scoped_birth_cursor_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    read: &ContextScopeRead<'_>,
) -> Result<u64> {
    read.validate(tx, scope)?;
    ensure!(
        read.facts().identity.as_ref().is_some_and(|identity| {
            identity.agent_id == scope.agent_id
                && identity.incarnation == scope.identity_incarnation
                && identity.status == AgentRegistryStatus::Active
        }),
        "birth cursor read scope retired"
    );
    ensure!(
        native_birth::installed(tx)?,
        crate::runtime::resident_input_evidence::InputQueryError::NeedsPreparation
    );
    Ok(native_birth::cursor_tx(tx, scope)?.unwrap_or(0))
}

/// Acquires one incremental `birth_after` `CapturedBirthInputs` cut inside an
/// active `DEFERRED` transaction over `BIRTH_ROWS` + `VersionedEvidenceCache`
/// (`#6049`, Stage 5) without mutating or reading `AgentSnapshot.input_evidence`.
pub(crate) fn prepare_captured_birth_inputs_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    selection: &crate::runtime::resident_input_evidence::InputQuerySelection,
    read: &ContextScopeRead<'_>,
    budget: &crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger,
) -> Result<crate::runtime::resident_input_evidence::CapturedBirthInputs> {
    read.validate(tx, scope)?;
    ensure!(
        read.facts().identity.as_ref().is_some_and(|identity| {
            identity.agent_id == scope.agent_id
                && identity.incarnation == scope.identity_incarnation
                && identity.status == AgentRegistryStatus::Active
        }),
        "birth input read scope retired"
    );
    let limits = budget.limits();
    let byte_limit = usize::try_from(
        limits
            .history_per_agent_bytes
            .checked_add(limits.pending_per_agent_bytes)
            .context("birth input read combined byte limit overflow")?,
    )?;
    let record_limit = usize::try_from(limits.record_limit)?;
    let request = InputEvidenceLoadRequest {
        query: Some(crate::runtime::resident_input_evidence::InputQueryRead {
            selection: selection.clone(),
            ledger: budget.clone(),
        }),
        windows: Vec::new(),
        mandatory_roots: BTreeSet::new(),
        interrupted_sources: BTreeSet::new(),
        selected_completion_brief_ids: BTreeSet::new(),
        record_limit,
        byte_limit,
    };
    let resident = prepare_input_records_tx(
        tx,
        scope,
        request.borrowed(),
        Some(read),
        false,
        prepare_attribution::Source::Generic,
    )?
    .with_budget(budget.clone())?;
    resident.capture_birth_inputs(selection, budget)
}

#[derive(Debug)]
struct ObservedInputQualification {
    fingerprint: Fingerprint,
    digest: String,
    canonical: Option<CanonicalInputEvidence>,
    attempt_turn_proof: Option<AttemptTurnProof>,
    revision: u64,
}

fn observe_input_qualification_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    binding: &Binding,
    key: &Key,
    fingerprint: Fingerprint,
) -> Result<ObservedInputQualification> {
    let revision = canonical_input::revision_on(tx, scope, key)?
        .ok_or_else(|| InputEvidenceSnapshotError::needs_preparation(scope, &key.id))?;
    ensure!(
        canonical_input::prune_revision_on(tx, scope, key)?.is_none(),
        "pruned evidence reappeared without committed writer"
    );
    // One materialization per selected body, reused for decode and digest.
    let payload = if key.family == Family::ToolExecution {
        None
    } else {
        let raw = payload_on(tx, &scope.agent_id, key)?.context("prepared evidence disappeared")?;
        ensure!(
            raw.len() == fingerprint.payload_bytes,
            "selected input body size changed within transaction"
        );
        Some(raw)
    };
    let actual_digest = match payload.as_ref() {
        Some(payload) => prepare_attribution::hash(payload.as_bytes()),
        None => normalized_payload_digest(
            fingerprint
                .content_hash
                .as_deref()
                .context("Tool projection needs canonical normalized content hash")?,
        )?,
    };
    if key.family != Family::ToolExecution
        && validate_canonical_payload_digest(scope, key, &fingerprint, &actual_digest).is_err()
    {
        observed_projection_drift(&key.id);
    }
    let canonical = payload
        .as_ref()
        .map(|payload| {
            decode_canonical_with_marker_on(
                tx,
                &scope.agent_id,
                key,
                payload,
                &fingerprint.revision_marker,
            )
        })
        .transpose()?;
    let attempt_turn_proof = match canonical.as_ref() {
        Some(CanonicalInputEvidence::Attempt(attempt)) => {
            Some(attempt_turn::for_load(tx, scope, binding, attempt)?)
        }
        _ => None,
    };
    Ok(ObservedInputQualification {
        fingerprint,
        digest: actual_digest,
        canonical,
        attempt_turn_proof,
        revision,
    })
}

fn prepare_input_records_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    request: InputEvidenceLoadRequestView<'_>,
    scope_read: Option<&ContextScopeRead<'_>>,
    include_live_protocol: bool,
    source: prepare_attribution::Source,
) -> Result<ResidentInputEvidence> {
    prepare_input_records_inner_tx(
        tx,
        scope,
        None,
        request,
        scope_read,
        include_live_protocol,
        source,
    )
}

fn prepare_input_records_inner_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    base_inputs: Option<&ResidentInputEvidence>,
    request: InputEvidenceLoadRequestView<'_>,
    scope_read: Option<&ContextScopeRead<'_>>,
    include_live_protocol: bool,
    source: prepare_attribution::Source,
) -> Result<ResidentInputEvidence> {
    let mut timer = crate::diagnostics::attribution::INPUT_PREPARE_RECORDS.start();
    let mut source_timer = source.stage().start();
    prepare_attribution::begin_run(source.label());
    let mutation_cursor = mutation_cursor_tx(tx, &scope.agent_id)?;
    let birth_cursor = native_birth::installed(tx)?
        .then(|| Ok::<u64, anyhow::Error>(native_birth::cursor_tx(tx, scope)?.unwrap_or(0)))
        .transpose()?;
    let verified_base = base_inputs.filter(|base| {
        let (fence_mutation, fence_birth) = base.incremental_fence();
        base.belongs_to(scope)
            && mutation_cursor.is_some()
            && birth_cursor.is_some()
            && fence_mutation == mutation_cursor
            && fence_birth == birth_cursor
    });
    // Only selector membership can cross an advance. Bodies, negative proofs,
    // protocol and query coverage still require the exact fence above.
    let advanced = match (base_inputs, mutation_cursor, birth_cursor) {
        (Some(base), Some(mutation), Some(birth))
            if verified_base.is_none() && base.belongs_to(scope) =>
        {
            let (old_mutation, old_birth) = base.incremental_fence();
            match (
                old_mutation.and_then(|old| mutation.checked_sub(old)),
                old_birth,
            ) {
                (Some(delta), Some(after)) => {
                    query_source::birth_only_families_tx(tx, scope, after, birth, delta)?
                }
                _ => None,
            }
        }
        _ => None,
    };
    let selector_base = |family| {
        verified_base.or_else(|| {
            base_inputs.filter(|_| {
                // Queue disposition is a separate source of message visibility.
                family != Family::Message
                    && advanced
                        .as_ref()
                        .is_some_and(|changed| !changed.contains(&family))
            })
        })
    };
    // At bootstrap an unverifiable required source prevents safe construction.
    // For a running agent the scheduler can reject the individual input
    // against this same fenced negative observation.
    let fail_unproven_current = matches!(source, prepare_attribution::Source::Bootstrap);
    let binding = binding_on(tx, scope)?;
    let query = match request.query.as_ref() {
        None => None,
        Some(req_query) => {
            if let Some(reused) = verified_base
                .and_then(|base| base.optional_query_coverage())
                .and_then(|cov| cov.for_selection(&req_query.selection).ok())
            {
                Some(query_source::PreparedInputQuery { coverage: reused })
            } else {
                Some(query_source::prepare_tx(tx, scope, &req_query.selection)?)
            }
        }
    };
    let mut windows = Vec::new();
    // Keep the loader's existing owning snapshot admission. An expanded
    // preparation set can move into that snapshot without another copy.
    let mut mandatory_roots = request.mandatory_roots.into_owned();

    if include_live_protocol {
        if let Some(base) = verified_base {
            mandatory_roots.extend(
                base.scheduler_execution_roots()
                    .map(|(family, id)| Key::new(family, id)),
            );
        } else {
            mandatory_roots.extend(qualified_live_protocol_keys(
                tx,
                scope,
                &binding,
                request.record_limit.min(MAX_RECORDS),
            )?);
        }
    }
    let mut selected = mandatory_roots.clone();
    if let Some(query) = &query {
        selected.extend(query.coverage.observation_keys().cloned());
    }
    selected.extend(
        request
            .selected_completion_brief_ids
            .iter()
            .map(|id| Key::new(Family::Brief, id)),
    );
    let mut transcript_turns = BTreeMap::new();
    for requested in request.windows {
        if requested.limit > requested.selector.maximum_candidates() {
            return Err(InputEvidenceSnapshotError::PolicyOutsideQualification {
                requested: requested.limit,
                maximum: requested.selector.maximum_candidates(),
            }
            .into());
        }
        if let Some(prepared) =
            selector_base(window_query(&requested.selector).0).and_then(|base| {
                base.coverage().windows.iter().find(|window| {
                    window.selector == requested.selector
                        && (requested.limit <= window.limit || window.is_exhaustive)
                })
            })
        {
            let keys: Vec<Key> = prepared
                .keys
                .iter()
                .take(requested.limit)
                .cloned()
                .collect();
            let exhaustive = prepared.is_exhaustive
                && (requested.limit >= prepared.limit || keys.len() == prepared.keys.len());
            selected.extend(keys.iter().cloned());
            windows.push(InputWindowCoverage {
                selector: requested.selector.clone(),
                limit: requested.limit,
                keys,
                is_exhaustive: exhaustive,
            });
            continue;
        }
        let mut keys = qualified_window_keys(
            tx,
            scope,
            &binding,
            &requested.selector,
            requested.limit.saturating_add(1),
        )?;
        let exhaustive = keys.len() <= requested.limit;
        keys.truncate(requested.limit);
        selected.extend(keys.iter().cloned());
        windows.push(InputWindowCoverage {
            selector: requested.selector.clone(),
            limit: requested.limit,
            keys,
            is_exhaustive: exhaustive,
        });
    }
    let mut execution_sources = mandatory_roots
        .iter()
        .filter(|key| key.family == Family::Message)
        .map(|key| key.id.clone())
        .collect::<BTreeSet<_>>();
    execution_sources.extend(request.interrupted_sources.iter().cloned());
    for key in mandatory_roots
        .iter()
        .filter(|key| key.family == Family::Attempt)
    {
        if let Some(record) = verified_base.and_then(|base| base.records_map().get(key)) {
            if let PreparedInputEvidence::Attempt(attempt) = &record.record {
                if let Some(source) = &attempt.source_message_id {
                    execution_sources.insert(source.clone());
                }
            }
            continue;
        }
        let source:Option<String> = tx.query_row("SELECT json_extract(payload_json,'$.source_message_id') FROM execution_protocol_attempts WHERE agent_id=?1 AND attempt_id=?2",params![scope.agent_id,key.id],|r|r.get(0)).optional()?.flatten();
        if let Some(source) = source {
            execution_sources.insert(source);
        }
    }
    let provider_lineage_roots = execution_sources.clone();
    let mut execution_coverage = if let Some(base) = verified_base {
        let mut cov = execution::load_incremental_coverage_tx(
            tx,
            scope,
            &base.coverage().execution,
            &execution_sources,
            request.record_limit,
            request.byte_limit,
        )?;
        cov.work_items = execution_work::load_incremental_tx(
            tx,
            scope,
            base,
            &mandatory_roots,
            &execution_sources,
        )?;
        cov
    } else {
        let mut cov = execution::load_coverage_tx(
            tx,
            scope,
            &binding,
            &execution_sources,
            request.record_limit,
            request.byte_limit,
        )?;
        cov.work_items =
            execution_work::load_tx(tx, scope, &binding, &mandatory_roots, &execution_sources)?;
        cov
    };
    let mut execution_bodies = execution_coverage.required_body_keys(&mandatory_roots);
    execution_bodies
        .extend(execution_coverage.required_interrupted_body_keys(&request.interrupted_sources)?);
    execution_bodies.extend(
        execution_coverage
            .work_items
            .iter()
            .filter(|(_, x)| {
                x.presence
                    == crate::runtime::resident_input_evidence::ExecutionWorkPresence::Present
            })
            .map(|(id, _)| Key::new(Family::WorkExecution, id)),
    );
    mandatory_roots.extend(execution_bodies.iter().cloned());
    selected.extend(execution_bodies);
    use crate::runtime::completion_sources::{completion_references, CompletionInputPath};
    // Attribution roots: the strict selection before the closure walk.
    let attribution_roots = selected.len() as u64;
    let mut attribution_edges = 0u64;
    let mut attribution_duplicate_edges = 0u64;
    let mut pending = VecDeque::from_iter(selected.iter().cloned().map(|key| {
        let path = if key.family == Family::Brief
            && request.selected_completion_brief_ids.contains(&key.id)
        {
            CompletionInputPath::Head(key.id.clone())
        } else {
            CompletionInputPath::Strict
        };
        (key, 0usize, path)
    }));
    // Window membership is an independent strict owning path, even when a
    // named completion head or Transcript also occurs in that window.
    pending.extend(
        mandatory_roots
            .iter()
            .cloned()
            .chain(
                windows
                    .iter()
                    .flat_map(|window| window.keys.iter().cloned()),
            )
            .map(|key| (key, 0, CompletionInputPath::Strict)),
    );
    let mut expanded_paths = BTreeSet::new();
    let mut completion_source_observations = Vec::new();
    let mut records: BTreeMap<Key, Arc<QualifiedInputEvidence>> = BTreeMap::new();
    let mut turn_transcript_keys = BTreeMap::new();
    let mut message_turn_keys = BTreeMap::new();
    let mut unavailable = BTreeSet::new();
    let mut recovery_source_absences = BTreeMap::new();
    let mut replay_source_absences = BTreeMap::new();
    let mut recovery_lineage_messages = BTreeSet::new();
    // Only qualified recovery Messages can name another lineage source. Its
    // body must qualify before that source's complete index is acquired.
    let mut provider_sources =
        BTreeMap::<String, (String, crate::types::TurnTerminalKind, usize)>::new();
    let mut expanded_provider_sources = BTreeSet::new();
    let active_cache = super::evidence_cache::active_cache_for_query_only_tx(tx);
    let mut prefetched: BTreeMap<Key, PrefetchedRecord> = BTreeMap::new();
    let mut bytes = 0usize;
    loop {
        attribution_edges = attribution_edges.saturating_add(1);
        let Some((key, depth, path)) = pending.pop_front() else {
            for window in windows
                .iter_mut()
                .filter(|window| matches!(window.selector, InputWindowSelector::OwnerTurns { .. }))
            {
                // A qualified legacy Turn loaded through another root can
                // match this owner even when its indexed owner is absent.
                window.project_from_records(records.values());
                transcript_turns.extend(
                    window
                        .keys
                        .iter()
                        .filter(|key| !turn_transcript_keys.contains_key(&key.id))
                        .map(|key| (key.clone(), 0)),
                );
            }
            if transcript_turns.is_empty() {
                break;
            }
            // Recovery can name a Turn that the history windows already loaded.
            // Expand demanded relations only after their Turn bodies qualify.
            let mut demanded = std::mem::take(&mut transcript_turns);
            demanded.retain(|key, _| {
                records.contains_key(key) && !turn_transcript_keys.contains_key(&key.id)
            });
            let cached =
                selector_base(Family::Transcript).map(|base| &base.coverage().turn_transcript_keys);
            let missing = demanded
                .keys()
                .map(|key| &key.id)
                .filter(|id| !cached.is_some_and(|map| map.contains_key(*id)));
            let mut queried = qualified_turn_transcript_keys(tx, scope, missing)?;
            for (key, depth) in demanded {
                let keys = queried
                    .remove(&key.id)
                    .or_else(|| cached?.get(&key.id).cloned())
                    .context("missing demanded turn transcript set")?;
                pending.extend(
                    keys.iter()
                        .cloned()
                        .map(|key| (key, depth + 1, CompletionInputPath::Strict)),
                );
                turn_transcript_keys.insert(key.id, keys);
            }
            continue;
        };
        if !expanded_paths.insert((key.clone(), path.clone())) {
            attribution_duplicate_edges = attribution_duplicate_edges.saturating_add(1);
            continue;
        }

        if depth > MAX_DEPTH {
            return Err(InputEvidenceSnapshotError::ResourceExhausted("reference depth").into());
        }
        let is_completion_edge = !matches!(path, CompletionInputPath::Strict);
        if let Some(record) = records.get(&key) {
            let head = match &path {
                CompletionInputPath::Strict => None,
                CompletionInputPath::Head(_) => Some(record.as_ref()),
                CompletionInputPath::Transcript(id) => {
                    records.get(&Key::new(Family::Brief, id)).map(Arc::as_ref)
                }
            };
            if is_completion_edge {
                for proof in super::work_snapshot::completion_source_observations_with_scope_tx(
                    tx,
                    scope,
                    &request.selected_completion_brief_ids,
                    &key,
                    scope_read,
                )? {
                    if !completion_source_observations.contains(&proof) {
                        completion_source_observations.push(proof);
                    }
                }
            }
            for (child, child_path) in completion_references(
                record,
                &path,
                head,
                &completion_source_observations,
                replay_references(record, &replay_source_absences)?,
            )? {
                selected.insert(child.clone());
                pending.push_back((child, depth + 1, child_path));
            }
            continue;
        }
        if unavailable.contains(&key) {
            continue;
        }
        if verified_base.is_some_and(|base| base.coverage().unavailable.contains(&key)) {
            unavailable.insert(key);
            continue;
        }

        let (qualified, prevalidated_assigned_turn, message_related_turn_id) = if let Some((
            base,
            base_qualified,
        )) = verified_base
            .and_then(|base| base.records_map().get(&key).map(|r| (base, Arc::clone(r))))
        {
            let prevalidated_turn = match &base_qualified.record {
                PreparedInputEvidence::Message(message) => {
                    base.coverage().message_turn_keys.get(&message.id).cloned()
                }
                _ => None,
            };
            (base_qualified, prevalidated_turn, None)
        } else {
            if !prefetched.contains_key(&key) {
                let batch_ids = collect_prefetch_ids(
                    &key,
                    &pending,
                    &records,
                    &unavailable,
                    &prefetched,
                    verified_base,
                );
                prefetch_family_batch_tx(
                    tx,
                    scope,
                    key.family,
                    &batch_ids,
                    active_cache.as_ref(),
                    &mut prefetched,
                )?;
            }
            let prefetched_record = prefetched
                .remove(&key)
                .context("prefetched input evidence entry missing")?;
            let (qualified, related_turn_id) = match prefetched_record {
                PrefetchedRecord::Tombstoned => {
                    // A retained, unbound canonical row is not evidence that a
                    // generation-scoped tombstone has reappeared.
                    ensure!(
                        canonical_input::revision_on(tx, scope, &key)?.is_none(),
                        "pruned evidence reappeared without committed writer"
                    );
                    unavailable.insert(key);
                    continue;
                }
                PrefetchedRecord::Missing => {
                    if key.family == Family::WorkExecution
                            && execution_coverage.work_items.get(&key.id).is_some_and(|x| {
                                x.presence
                                    == crate::runtime::resident_input_evidence::ExecutionWorkPresence::Absent
                            })
                        {
                            unavailable.insert(key);
                            continue;
                        }
                    // A strictly referenced record that is neither retained,
                    // tombstoned, nor covered by an explicit work-item absence is a
                    // persistent agent-local inconsistency. At bootstrap the same
                    // transaction has confirmed this scope's incarnation, so the
                    // error carries the typed proof the constructor needs to
                    // isolate this one agent (#4976); every other reader keeps the
                    // ordinary preparation requirement.
                    return Err(if fail_unproven_current {
                        InputEvidenceSnapshotError::StrictReferenceMissingWithoutTombstone {
                            agent_id: scope.agent_id.clone(),
                            incarnation: scope.identity_incarnation,
                            evidence_id: format!("{}:{}", key.family.as_str(), key.id),
                        }
                    } else {
                        InputEvidenceSnapshotError::needs_preparation(
                            scope,
                            format!(
                                "{}:{} unavailable without tombstone",
                                key.family.as_str(),
                                key.id
                            ),
                        )
                    }
                    .into());
                }
                PrefetchedRecord::NeedsPreparation => {
                    return Err(
                        InputEvidenceSnapshotError::needs_preparation(scope, &key.id).into(),
                    );
                }
                PrefetchedRecord::CachedHit {
                    entry,
                    related_turn_id,
                } => {
                    prepare_attribution::count(
                        &crate::diagnostics::attribution::INPUT_PREPARE_CACHE_HIT,
                        1,
                    );
                    prepare_attribution::count(
                        prepare_attribution::family_stage(key.family),
                        entry.payload_bytes as u64,
                    );
                    prepare_attribution::record_family_load(key.family, entry.payload_bytes as u64);
                    let qualified = match &entry.qualified.record {
                        PreparedInputEvidence::Attempt(attempt) => {
                            let proof = attempt_turn::for_load(tx, scope, &binding, attempt)?;
                            if entry.qualified.attempt_turn_keys.as_ref() == Some(&proof.turn_keys)
                            {
                                entry.qualified
                            } else {
                                let mut updated = (*entry.qualified).clone();
                                let attempt_keys_bytes = json_encoded_len(&proof.turn_keys)?;
                                updated.resident_bytes = entry
                                    .payload_bytes
                                    .saturating_add(16)
                                    .saturating_add(attempt_keys_bytes);
                                updated.attempt_turn_keys = Some(proof.turn_keys);
                                Arc::new(updated)
                            }
                        }
                        _ => entry.qualified,
                    };
                    (qualified, related_turn_id)
                }
                PrefetchedRecord::Row(mut row) => {
                    if active_cache.is_some() {
                        prepare_attribution::count(
                            &crate::diagnostics::attribution::INPUT_PREPARE_CACHE_MISS,
                            1,
                        );
                    }
                    let cache_put = row.cache_put.take();
                    let raw_payload_bytes = if key.family == Family::ToolExecution {
                        0
                    } else {
                        row.fingerprint.payload_bytes
                    };
                    let (observed, record) =
                        observe_prefetched_qualification_tx(tx, scope, &binding, &key, row)?;
                    let message_related_turn_id = observed.fingerprint.related_turn_id.clone();
                    let qualified = Arc::new(qualified(
                        scope,
                        key.clone(),
                        observed.revision,
                        observed.digest,
                        observed.fingerprint,
                        record,
                        observed.attempt_turn_proof,
                    )?);
                    if let (Some(ctx), Some((cache_key, read_gen))) =
                        (active_cache.as_ref(), cache_put)
                    {
                        ctx.cache.put_if_uninvalidated(
                            cache_key,
                            super::evidence_cache::CachedEvidenceEntry {
                                qualified: Arc::clone(&qualified),
                                payload_bytes: raw_payload_bytes,
                            },
                            read_gen,
                        );
                    }
                    (qualified, message_related_turn_id)
                }
            };
            (qualified, None, related_turn_id)
        };
        bytes = bytes.saturating_add(qualified.resident_bytes);

        if let Some(existing_proof) =
            verified_base.and_then(|base| base.coverage().replay_source_absences.get(&key.id))
        {
            if existing_proof.matches(&qualified) {
                replay_source_absences.insert(key.id.clone(), existing_proof.clone());
            }
        } else if let Some(proof) = replay_source_absence_tx(tx, scope, &qualified)? {
            replay_source_absences.insert(key.id.clone(), proof);
        }
        let mut refs = replay_references(&qualified, &replay_source_absences)?;
        if let PreparedInputEvidence::Message(message) = &qualified.record {
            let assigned = match prevalidated_assigned_turn {
                Some(already_observed) => already_observed,
                None => match message_related_turn_id.as_deref() {
                    Some(turn) if optional_turn_present_tx(tx, scope, turn)? => {
                        Some(turn.to_owned())
                    }
                    _ => None,
                },
            };
            if let Some(turn) = assigned.as_ref() {
                refs.insert(Key::new(Family::Turn, turn));
            }
            message_turn_keys.insert(message.id.clone(), assigned);
            if let Some((turn, source, terminal)) = provider_lineage_roots
                .contains(&message.id)
                .then(|| crate::runtime::provider_recovery::continuity_sources(message))
                .and_then(|source| source.ok().flatten())
            {
                recovery_lineage_messages.insert(message.id.clone());
                // Asserted IDs are observed only after their incoming Message
                // qualified, on this original coherent transaction.
                let (children, actual) = recovery_source_children_tx(
                    tx,
                    scope,
                    &binding,
                    &qualified,
                    &turn,
                    &source,
                    terminal,
                    &mut recovery_source_absences,
                    fail_unproven_current,
                    (request.record_limit, request.byte_limit),
                    (depth + 1 > MAX_DEPTH)
                        .then_some(RecoveryBranchStop::ReferenceDepth(depth + 1)),
                )?;
                if let Some(terminal) = actual {
                    if let Some((previous_turn, previous_terminal, _)) =
                        provider_sources.get(&source)
                    {
                        ensure!(
                            previous_turn == &turn && previous_terminal == &terminal,
                            "provider recovery lineage source has conflicting Turn facts"
                        );
                    } else {
                        provider_sources
                            .insert(source.clone(), (turn.clone(), terminal, depth + 1));
                    }
                }
                for child in children {
                    mandatory_roots.insert(child.clone());
                    selected.insert(child.clone());
                    pending.push_back((child, 0, CompletionInputPath::Strict));
                }
            }
        }
        let head = match &path {
            CompletionInputPath::Strict => None,
            CompletionInputPath::Head(_) => Some(qualified.as_ref()),
            CompletionInputPath::Transcript(id) => {
                records.get(&Key::new(Family::Brief, id)).map(Arc::as_ref)
            }
        };
        if is_completion_edge {
            for proof in super::work_snapshot::completion_source_observations_with_scope_tx(
                tx,
                scope,
                &request.selected_completion_brief_ids,
                &key,
                scope_read,
            )? {
                if !completion_source_observations.contains(&proof) {
                    completion_source_observations.push(proof);
                }
            }
        }
        for (child, child_path) in completion_references(
            &qualified,
            &path,
            head,
            &completion_source_observations,
            refs,
        )? {
            selected.insert(child.clone());
            pending.push_back((child, depth + 1, child_path));
        }
        records.insert(key, qualified);
        loop {
            let ready_sources = provider_sources
                .iter()
                .filter(|(source, _)| {
                    !expanded_provider_sources.contains(*source)
                        && records.contains_key(&Key::new(Family::Message, *source))
                })
                .map(|(source, facts)| (source.clone(), facts.clone()))
                .collect::<Vec<_>>();
            if ready_sources.is_empty() {
                break;
            }
            for (source, (turn_id, _terminal, source_depth)) in ready_sources {
                debug_assert!(source_depth <= MAX_DEPTH);
                let source_key = Key::new(Family::Message, &source);
                let source_record = records
                    .get(&source_key)
                    .context("qualified lineage source disappeared")?;
                let PreparedInputEvidence::Message(source_message) = &source_record.record else {
                    anyhow::bail!("provider lineage source key has a different family");
                };
                let assigned = message_turn_keys
                    .get(&source)
                    .and_then(|turn| turn.as_deref())
                    .context("proved provider source assignment disappeared")?;
                // The immutable assignment selects the complete original-hint
                // candidate set. Replay authority is checked after its finite
                // canonical Turn/Attempt closure has qualified below.
                mandatory_roots.insert(Key::new(Family::Turn, assigned));
                if let Some((prior_turn, prior_source, prior_terminal)) =
                    crate::runtime::provider_recovery::continuity_sources(source_message)
                        .ok()
                        .flatten()
                        .filter(|_| recovery_lineage_messages.insert(source.clone()))
                {
                    let (children, actual) = recovery_source_children_tx(
                        tx,
                        scope,
                        &binding,
                        source_record,
                        &prior_turn,
                        &prior_source,
                        prior_terminal,
                        &mut recovery_source_absences,
                        false,
                        (request.record_limit, request.byte_limit),
                        (source_depth + 1 > MAX_DEPTH)
                            .then_some(RecoveryBranchStop::ProviderLineageDepth(source_depth + 1)),
                    )?;
                    if let Some(prior_terminal) = actual {
                        if let Some((previous_turn, previous_terminal, _)) =
                            provider_sources.get(&prior_source)
                        {
                            ensure!(
                                previous_turn == &prior_turn
                                    && previous_terminal == &prior_terminal,
                                "provider recovery lineage source has conflicting Turn facts"
                            );
                        } else {
                            provider_sources.insert(
                                prior_source.clone(),
                                (prior_turn.clone(), prior_terminal, source_depth + 1),
                            );
                        }
                    }
                    for child in children {
                        mandatory_roots.insert(child.clone());
                        selected.insert(child.clone());
                        pending.push_back((child, 0, CompletionInputPath::Strict));
                    }
                }
                execution_sources.insert(source.clone());
                let fresh = execution::load_coverage_tx(
                    tx,
                    scope,
                    &binding,
                    &execution_sources,
                    request.record_limit,
                    request.byte_limit,
                )?;
                // The original read transaction fixes these frontiers. Keep the
                // independently prepared Work observations and replace sources.
                ensure!(
                    fresh.initialized == execution_coverage.initialized
                        && fresh.open_attempt_ids == execution_coverage.open_attempt_ids
                        && fresh.nonterminal_work_item_ids
                            == execution_coverage.nonterminal_work_item_ids,
                    "provider lineage changed the coherent execution frontier"
                );
                execution_coverage.sources = fresh.sources;
                execution_coverage.source(&source)?;
                let mut candidates = execution_coverage.required_body_keys(&mandatory_roots);
                candidates.extend(
                    execution_coverage
                        .source(&source)?
                        .attempts
                        .values()
                        .filter(|attempt| {
                            !attempt.pruned
                                && attempt.turn_id_hint == source_message.turn_id
                                && attempt.terminal_outcome_id.is_some()
                                && matches!(
                                    attempt.state,
                                    ExecutionAttemptState::Settled
                                        | ExecutionAttemptState::Interrupted
                                )
                        })
                        .map(|attempt| Key::new(Family::Attempt, &attempt.attempt_id)),
                );
                for child in candidates {
                    mandatory_roots.insert(child.clone());
                    selected.insert(child.clone());
                    pending.push_back((child, 0, CompletionInputPath::Strict));
                }
                transcript_turns
                    .entry(Key::new(Family::Turn, turn_id))
                    .or_insert(0);
                expanded_provider_sources.insert(source);
            }
        }
    }
    for source in &expanded_provider_sources {
        let (turn, _, _) = &provider_sources[source];
        let assigned = message_turn_keys[source]
            .as_deref()
            .context("provider lineage assignment disappeared")?;
        if assigned != turn {
            provider_replay::validate_for_scope(
                Some(scope),
                &records,
                &execution_coverage,
                source,
                turn,
                assigned,
            )?;
        }
    }
    timer.rows(records.len());
    source_timer.rows(records.len());
    prepare_attribution::count(
        &crate::diagnostics::attribution::INPUT_PREPARE_CLOSURE_ROOTS,
        attribution_roots,
    );
    prepare_attribution::count(
        &crate::diagnostics::attribution::INPUT_PREPARE_CLOSURE_RECORDS,
        records.len() as u64,
    );
    prepare_attribution::count(
        &crate::diagnostics::attribution::INPUT_PREPARE_CLOSURE_EDGES,
        attribution_edges,
    );
    prepare_attribution::count(
        &crate::diagnostics::attribution::INPUT_PREPARE_CLOSURE_DUP_EDGES,
        attribution_duplicate_edges,
    );
    prepare_attribution::finish_run(prepare_attribution::RunStats {
        source: source.label(),
        roots: attribution_roots,
        records: records.len() as u64,
        edges: attribution_edges,
        duplicate_edges: attribution_duplicate_edges,
        resident_bytes: bytes as u64,
        ..Default::default()
    });
    let query = query.map(|query| query.coverage);
    let mut resident = ResidentInputEvidence::bootstrap_with_query(
        scope.clone(),
        records.into_values().collect(),
        InputEvidenceCoverage {
            selected_completion_brief_ids: request.selected_completion_brief_ids.into_owned(),
            completion_source_observations,
            recovery_source_absences,
            replay_source_absences,
            recovery_lineage_messages,
            execution: execution_coverage,
            windows,
            mandatory_roots,
            turn_transcript_keys,
            message_turn_keys,
            unavailable,
            record_limit: request.record_limit.min(MAX_RECORDS),
            byte_limit: request.byte_limit,
        },
        query,
    )?;
    if mutation_cursor.is_some() && birth_cursor.is_some() {
        resident = resident.with_incremental_fence(mutation_cursor, birth_cursor);
    }
    Ok(resident)
}

const INPUT_EVIDENCE_MUTATION_SEQUENCE: &str = "input_evidence_mutation";

fn runtime_sequences_installed_tx(tx: &Transaction<'_>) -> Result<bool> {
    Ok(tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='runtime_sequences')",
        [],
        |row| row.get(0),
    )?)
}

/// Reads the durable per-agent `InputEvidence` mutation cursor from `tx`'s own
/// SQLite WAL snapshot so incremental `CoverageMiss` fences are strictly
/// MVCC-consistent with every row read in `tx` (#5810).
pub(in crate::runtime_db) fn mutation_cursor_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
) -> Result<Option<u64>> {
    if !runtime_sequences_installed_tx(tx)? {
        return Ok(None);
    }
    let scope_key = holon_storage::sequences::agent_sequence_scope(agent_id);
    let cursor: i64 = tx.query_row(
        "SELECT COALESCE(
            (SELECT last_value FROM runtime_sequences WHERE domain = ?1 AND scope_key = ?2),
            0
         )",
        params![INPUT_EVIDENCE_MUTATION_SEQUENCE, scope_key],
        |row| row.get(0),
    )?;
    Ok(Some(
        u64::try_from(cursor).context("negative input_evidence_mutation sequence")?,
    ))
}

/// Advances `agent_id`'s durable `InputEvidence` mutation cursor inside the
/// active SQLite writer transaction `tx`, covering in-place updates of existing
/// records (which do not allocate a new `input_evidence_birth` sequence),
/// prunes, retention passes, and turn content deletions.
pub(in crate::runtime_db) fn bump_input_evidence_mutation_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    step: u64,
) -> Result<Option<(u64, u64)>> {
    if step == 0 || !runtime_sequences_installed_tx(tx)? {
        return Ok(None);
    }
    let scope_key = holon_storage::sequences::agent_sequence_scope(agent_id);
    let step_i64 = i64::try_from(step).context("input_evidence_mutation step overflow")?;
    let next_i64: i64 = tx.query_row(
        "INSERT INTO runtime_sequences(domain, scope_key, last_value)
         VALUES (?1, ?2, ?3)
         ON CONFLICT(domain, scope_key) DO UPDATE SET
           last_value = runtime_sequences.last_value + excluded.last_value
         RETURNING last_value",
        params![INPUT_EVIDENCE_MUTATION_SEQUENCE, scope_key, step_i64],
        |row| row.get(0),
    )?;
    let next = u64::try_from(next_i64).context("negative input_evidence_mutation sequence")?;
    let prev = next
        .checked_sub(step)
        .context("input_evidence_mutation sequence underflow")?;
    Ok(Some((prev, next)))
}
fn replay_source_absence_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    record: &QualifiedInputEvidence,
) -> Result<Option<ReplaySourceAbsence>> {
    ensure!(
        record.locator.scope == *scope,
        "replay observation scope differs"
    );
    let PreparedInputEvidence::Turn(turn) = &record.record else {
        return Ok(None);
    };
    let Some(replay) = turn.replay.as_ref().filter(|replay| {
        replay.reason == "interrupted_queue_claim_reentry"
            && !replay.source_message_id.trim().is_empty()
            && !replay.source_turn_id.trim().is_empty()
    }) else {
        return Ok(None);
    };
    // Global witnesses include foreign, prior-incarnation and pruned bodies.
    let witnessed = canonical_input::known_on(tx, &Key::new(Family::Turn, &replay.source_turn_id))?;
    Ok((!witnessed).then(|| ReplaySourceAbsence {
        replay_turn: record.locator.clone(),
        source_message_id: replay.source_message_id.clone(),
        source_turn_id: replay.source_turn_id.clone(),
    }))
}

/// A missing asserted source is authority evidence only if no canonical row
/// (including a foreign agent), prior qualification or pruning witness exists.
/// This observes metadata; it never adopts or materializes an unqualified body.
fn recovery_source_children_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    binding: &Binding,
    recovery: &QualifiedInputEvidence,
    turn: &str,
    source: &str,
    terminal: crate::types::TurnTerminalKind,
    observations: &mut BTreeMap<String, RecoverySourceAbsence>,
    required: bool,
    limits: (usize, usize),
    mut stop: Option<RecoveryBranchStop>,
) -> Result<(Vec<Key>, Option<crate::types::TurnTerminalKind>)> {
    let children = [
        Key::new(Family::Message, source),
        Key::new(Family::Turn, turn),
    ];
    let mut absent = BTreeSet::new();
    let mut unproven_body = false;
    for key in children.iter().filter(|_| stop.is_none()) {
        if !canonical_input::known_on(tx, key)? {
            absent.insert(key.clone());
        } else if canonical_input::revision_on(tx, scope, key)?.is_none()
            || canonical_input::prune_revision_on(tx, scope, key)?.is_some()
        {
            // A foreign address or tombstone defeats absence but never
            // grants authority in this incarnation.
            unproven_body = true;
        }
    }
    if stop.is_none() && (unproven_body || !absent.is_empty()) {
        // Two never-existing records already have a negative proof. A
        // partial pair cannot supply authority for a live recovery.
        if required && (unproven_body || absent.len() != children.len()) {
            return Err(InputEvidenceSnapshotError::UnprovenCurrentRecoverySource {
                agent_id: scope.agent_id.clone(),
                incarnation: scope.identity_incarnation,
                message_id: recovery.locator.key.id.clone(),
            }
            .into());
        }
        if !required {
            stop = Some(RecoveryBranchStop::UnprovenSource);
        }
    }
    let mut actual_terminal = None;
    if stop.is_none() && absent.is_empty() {
        let row: Option<(bool, Option<String>)> = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM messages WHERE agent_id=?1 AND evidence_id=?2),
                    terminal_kind
               FROM turn_records WHERE agent_id=?1 AND turn_id=?3",
                params![scope.agent_id, source, turn],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let assigned = present_input_turn_on(tx, scope, source)?;
        if let (Some((true, Some(kind))), Some(assigned)) = (row, assigned) {
            let proof = recovery_terminal_proof_tx(
                tx, scope, binding, source, turn, &assigned, &kind, limits,
            );
            match proof {
                Ok(kind) => actual_terminal = Some(kind),
                // A proof can fail because its evidence is unavailable or
                // disagrees. A database or policy failure is not a local
                // lineage observation and must still fail the caller.
                Err(error)
                    if error.downcast_ref::<rusqlite::Error>().is_some()
                        || error
                            .downcast_ref::<InputEvidenceSnapshotError>()
                            .is_some_and(|error| {
                                matches!(
                                    error,
                                    InputEvidenceSnapshotError::RetiredScope
                                        | InputEvidenceSnapshotError::PolicyOutsideQualification {
                                            ..
                                        }
                                        | InputEvidenceSnapshotError::ResourceExhausted(_)
                                )
                            }) =>
                {
                    return Err(error);
                }
                Err(_) => {}
            }
        }
        match actual_terminal {
            None if required => {
                return Err(InputEvidenceSnapshotError::UnprovenCurrentRecoverySource {
                    agent_id: scope.agent_id.clone(),
                    incarnation: scope.identity_incarnation,
                    message_id: recovery.locator.key.id.clone(),
                }
                .into());
            }
            None => stop = Some(RecoveryBranchStop::UnprovenSource),
            Some(kind) if !crate::runtime::provider_recovery::is_recoverable_terminal(kind) => {
                stop = Some(RecoveryBranchStop::TerminalDoesNotPermitRecovery(kind));
            }
            Some(_) => {}
        }
    }
    if stop.is_some()
        || !absent.is_empty()
        || actual_terminal.is_some_and(|actual| actual != terminal)
    {
        let reason = match stop {
            Some(RecoveryBranchStop::ReferenceDepth(_)) => "reference_depth",
            Some(RecoveryBranchStop::ProviderLineageDepth(_)) => "provider_lineage_depth",
            Some(RecoveryBranchStop::UnprovenSource) => "unproven_source",
            Some(RecoveryBranchStop::TerminalDoesNotPermitRecovery(_)) => {
                "terminal_not_recoverable"
            }
            None if !absent.is_empty() => "source_absent",
            None => "durable_terminal_selected",
        };
        let boundary_depth = match stop {
            Some(
                RecoveryBranchStop::ReferenceDepth(depth)
                | RecoveryBranchStop::ProviderLineageDepth(depth),
            ) => Some(depth),
            _ => None,
        };
        tracing::info!(
            agent_id = %scope.agent_id,
            recovery_message_id = %recovery.locator.key.id,
            source_message_id = source,
            source_turn_id = turn,
            reason,
            ?boundary_depth,
            expected_terminal = ?terminal,
            ?actual_terminal,
            disposition = if stop.is_some() || !absent.is_empty() { "not_followed" } else { "followed" },
            "provider recovery snapshot lineage decision"
        );
    }
    if stop.is_some() || !absent.is_empty() {
        ensure!(
            recovery.locator.scope == *scope && recovery.locator.key.family == Family::Message,
            "recovery absence observation scope differs"
        );
        observations.insert(
            recovery.locator.key.id.clone(),
            RecoverySourceAbsence {
                recovery_message: recovery.locator.clone(),
                source_message_id: source.into(),
                source_turn_id: turn.into(),
                terminal_kind: terminal,
                absent: absent.clone(),
                stop,
            },
        );
    }
    Ok((
        children
            .into_iter()
            .filter(|key| stop.is_none() && !absent.contains(key))
            .collect(),
        actual_terminal.filter(|_| stop.is_none()),
    ))
}

/// Prove a finite terminal edge before letting it grant any new closure
/// roots. Fixed-seed evidence can qualify here without updating an alias;
/// the normal snapshot walk materializes only the accepted branch.
fn recovery_terminal_proof_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    binding: &Binding,
    source: &str,
    turn: &str,
    assigned: &str,
    terminal: &str,
    (record_limit, byte_limit): (usize, usize),
) -> Result<crate::types::TurnTerminalKind> {
    let mut records = BTreeMap::<Key, Arc<QualifiedInputEvidence>>::new();
    let mut bytes = 0usize;
    let mut load = |key: Key| -> Result<_> {
        if let Some(record) = records.get(&key) {
            return Ok(Arc::clone(record));
        }
        let fingerprint = fingerprint_on(tx, &scope.agent_id, &key)?
            .context("provider terminal proof body is missing")?;
        if records.len() >= record_limit.min(MAX_RECORDS) {
            return Err(InputEvidenceSnapshotError::ResourceExhausted("reference count").into());
        }
        bytes = bytes.saturating_add(fingerprint.payload_bytes);
        if bytes > byte_limit {
            return Err(InputEvidenceSnapshotError::ResourceExhausted("reference bytes").into());
        }
        let observed = observe_input_qualification_tx(tx, scope, binding, &key, fingerprint)?;
        let record = prepare_record_on(tx, &scope.agent_id, &key, observed.canonical)?;
        let qualified = Arc::new(qualified(
            scope,
            key.clone(),
            observed.revision,
            observed.digest,
            observed.fingerprint,
            record,
            observed.attempt_turn_proof,
        )?);
        records.insert(key, qualified.clone());
        Ok(qualified)
    };
    let message = load(Key::new(Family::Message, source))?;
    let terminal_turn = load(Key::new(Family::Turn, turn))?;
    let PreparedInputEvidence::Turn(record) = &terminal_turn.record else {
        anyhow::bail!("provider terminal proof has no Turn");
    };
    let kind = serde_json::from_value(serde_json::Value::String(terminal.to_owned()))?;
    ensure!(
        matches!(&message.record, PreparedInputEvidence::Message(message)
            if message.agent_id == scope.agent_id && message.id == source)
            && record.agent_id == scope.agent_id
            && record.turn_id == turn
            && record
                .trigger
                .as_ref()
                .and_then(|trigger| trigger.message_id.as_deref())
                == Some(source)
            && record.input_message_ids.iter().any(|id| id == source)
            && record.terminal.as_ref().map(|summary| summary.kind) == Some(kind),
        "provider terminal proof does not match the durable input and Turn"
    );
    if assigned != turn {
        let execution = execution::load_coverage_tx(
            tx,
            scope,
            binding,
            &BTreeSet::from([source.to_owned()]),
            record_limit,
            byte_limit,
        )?;
        provider_replay::validate_with(load, &execution, source, turn, assigned)?;
    }
    Ok(kind)
}

/// Metadata-only attribution for Input reference-closure preparation.
/// Counters are content-free (counts, bytes, nanoseconds); stage timers
/// follow the shared attribution contract (attempts include errors).
mod prepare_attribution {
    use super::Family;
    use crate::diagnostics::attribution::{self, Stage};
    use std::cell::RefCell;
    use std::collections::BTreeMap;
    use std::time::Duration;

    /// Entry surface that triggered a preparation pass.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum Source {
        Bootstrap,
        OwnerChange,
        CoverageMiss,
        ValidatedRecovery,
        Context,
        Generic,
    }

    impl Source {
        pub(super) fn stage(self) -> &'static Stage {
            match self {
                Source::Bootstrap | Source::OwnerChange => {
                    &attribution::INPUT_PREPARE_SOURCE_OWNER_CHANGE
                }
                Source::CoverageMiss => &attribution::INPUT_PREPARE_SOURCE_COVERAGE_MISS,
                Source::ValidatedRecovery => &attribution::INPUT_PREPARE_SOURCE_VALIDATED_RECOVERY,
                Source::Context => &attribution::INPUT_PREPARE_SOURCE_CONTEXT,
                Source::Generic => &attribution::INPUT_PREPARE_SOURCE_GENERIC,
            }
        }
    }

    pub(super) fn family_stage(family: Family) -> &'static Stage {
        match family {
            Family::Message => &attribution::INPUT_PREPARE_FAMILY_MESSAGE,
            Family::Turn => &attribution::INPUT_PREPARE_FAMILY_TURN,
            Family::ToolExecution => &attribution::INPUT_PREPARE_FAMILY_TOOL_EXECUTION,
            Family::Brief => &attribution::INPUT_PREPARE_FAMILY_BRIEF,
            Family::Transcript => &attribution::INPUT_PREPARE_FAMILY_TRANSCRIPT,
            Family::Attempt => &attribution::INPUT_PREPARE_FAMILY_ATTEMPT,
            Family::Outcome => &attribution::INPUT_PREPARE_FAMILY_OUTCOME,
            Family::WorkExecution => &attribution::INPUT_PREPARE_FAMILY_WORK_EXECUTION,
        }
    }

    /// Count a metadata-only value without a timing dimension.
    pub(super) fn count(stage: &'static Stage, value: u64) {
        stage.record(Duration::ZERO, value);
    }

    /// One preparation run's metadata-only summary. Content-free: counts,
    /// bytes, and family/source labels only.
    #[derive(Debug, Default, Clone)]
    pub(super) struct RunStats {
        #[cfg_attr(not(test), allow(dead_code))]
        pub(super) source: &'static str,
        pub(super) roots: u64,
        pub(super) records: u64,
        pub(super) edges: u64,
        pub(super) duplicate_edges: u64,
        pub(super) qualification_backfills: u64,
        pub(super) resident_bytes: u64,
        pub(super) family_records: BTreeMap<&'static str, u64>,
        pub(super) family_payload_bytes: BTreeMap<&'static str, u64>,
    }

    impl RunStats {
        /// Family holding the strictly largest payload bytes; `None` when no
        /// family loaded or the evidence ties (the report says unknown).
        #[cfg_attr(not(test), allow(dead_code))]
        pub(super) fn dominant_family(&self) -> Option<&'static str> {
            let mut best_bytes = 0u64;
            let mut best: Option<&'static str> = None;
            let mut tie = false;
            for (family, bytes) in &self.family_payload_bytes {
                let bytes = *bytes;
                if bytes == 0 {
                    continue;
                }
                match best {
                    Some(_) if bytes > best_bytes => {
                        best_bytes = bytes;
                        best = Some(*family);
                        tie = false;
                    }
                    Some(_) if bytes == best_bytes => tie = true,
                    None => {
                        best_bytes = bytes;
                        best = Some(*family);
                    }
                    Some(_) => {}
                }
            }
            if tie {
                None
            } else {
                best
            }
        }
    }

    impl Source {
        pub(super) fn label(self) -> &'static str {
            match self {
                Source::Bootstrap | Source::OwnerChange => "owner_change",
                Source::CoverageMiss => "coverage_miss",
                Source::ValidatedRecovery => "validated_recovery",
                Source::Context => "context",
                Source::Generic => "generic",
            }
        }
    }

    pub(super) fn family_label(family: Family) -> &'static str {
        match family {
            Family::Message => "message",
            Family::Turn => "turn",
            Family::ToolExecution => "tool_execution",
            Family::Brief => "brief",
            Family::Transcript => "transcript",
            Family::Attempt => "attempt",
            Family::Outcome => "outcome",
            Family::WorkExecution => "work_execution",
        }
    }

    thread_local! {
        static CURRENT_RUN: RefCell<Option<RunStats>> = const { RefCell::new(None) };
        static LAST_RUN: RefCell<Option<RunStats>> = const { RefCell::new(None) };
    }

    /// Begin a run; a previous unfinished (failed) run is discarded.
    pub(super) fn begin_run(source: &'static str) {
        CURRENT_RUN.with(|slot| {
            *slot.borrow_mut() = Some(RunStats {
                source,
                ..RunStats::default()
            });
        });
    }

    /// Publish the finished run, keeping what CURRENT_RUN accumulated.
    /// Walk totals come from the caller; per-record observations already
    /// accumulated in CURRENT_RUN win over the fallback literal.
    pub(super) fn finish_run(stats: RunStats) {
        let finished = match CURRENT_RUN.with(|slot| slot.borrow_mut().take()) {
            Some(mut run) => {
                run.roots = stats.roots;
                run.records = stats.records;
                run.edges = stats.edges;
                run.duplicate_edges = stats.duplicate_edges;
                run.resident_bytes = stats.resident_bytes;
                run
            }
            None => stats,
        };
        LAST_RUN.with(|slot| *slot.borrow_mut() = Some(finished));
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) fn take_last_run() -> Option<RunStats> {
        LAST_RUN.with(|slot| slot.borrow_mut().take())
    }

    pub(super) fn record_family_load(family: Family, payload_bytes: u64) {
        CURRENT_RUN.with(|slot| {
            if let Some(run) = slot.borrow_mut().as_mut() {
                *run.family_records.entry(family_label(family)).or_default() += 1;
                *run.family_payload_bytes
                    .entry(family_label(family))
                    .or_default() += payload_bytes;
            }
        });
    }

    pub(super) fn record_qualification_backfill() {
        CURRENT_RUN.with(|slot| {
            if let Some(run) = slot.borrow_mut().as_mut() {
                run.qualification_backfills += 1;
            }
        });
    }

    /// Time one reader-side digest computation. `bytes_digest` stays the
    /// shared primitive; only validation/read paths route through here.
    pub(super) fn hash(bytes: &[u8]) -> String {
        let mut timer = attribution::INPUT_PREPARE_HASH.start();
        timer.rows(bytes.len());
        super::bytes_digest(bytes)
    }
}

/// Zero-allocation byte counter for sizing serialized JSON projections.
struct ByteCountWriter(usize);

impl std::io::Write for ByteCountWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0 = self.0.saturating_add(buf.len());
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn json_encoded_len<T: Serialize>(value: &T) -> Result<usize> {
    let mut counter = ByteCountWriter(0);
    serde_json::to_writer(&mut counter, value)?;
    Ok(counter.0)
}

fn qualified(
    scope: &InputEvidenceScope,
    key: Key,
    revision: u64,
    digest: String,
    fingerprint: Fingerprint,
    record: PreparedInputEvidence,
    attempt_turn_proof: Option<AttemptTurnProof>,
) -> Result<QualifiedInputEvidence> {
    let mut sizing_timer = crate::diagnostics::attribution::INPUT_PREPARE_SIZING.start();
    ensure!(
        record.key() == key,
        "prepared evidence key projection mismatch"
    );
    let attempt_turn_keys = attempt_turn_proof.map(|proof| proof.turn_keys);
    ensure!(
        matches!(record, PreparedInputEvidence::Attempt(_)) == attempt_turn_keys.is_some(),
        "Attempt relation metadata differs from record family"
    );
    let attempt_keys_bytes = match &attempt_turn_keys {
        None => 4, // JSON "null"
        Some(keys) => json_encoded_len(keys)?,
    };
    let record_bytes = match &record {
        // ToolExecution retains only a bounded scalar projection, never raw
        // payload_json, so size the projected struct without heap allocation.
        PreparedInputEvidence::ToolExecution(_) => json_encoded_len(&record)?,
        // All other families retain the decoded canonical payload; use its
        // exact raw payload_json byte length plus the enum tag wrapper instead
        // of re-serializing every record back to JSON.
        _ => fingerprint.payload_bytes.saturating_add(16),
    };
    let resident_bytes = record_bytes.saturating_add(attempt_keys_bytes);
    sizing_timer.rows(resident_bytes);

    if let PreparedInputEvidence::Transcript(entry) = &record {
        ensure!(
            entry
                .data
                .get("turn_id")
                .and_then(serde_json::Value::as_str)
                == fingerprint.related_turn_id.as_deref(),
            "Transcript payload and normalized Turn linkage differ"
        );
    }
    let owner = match &record {
        PreparedInputEvidence::Turn(x) => Some(x.effective_owner()),
        _ => None,
    };
    Ok(QualifiedInputEvidence {
        locator: EvidenceLocator {
            scope: scope.clone(),
            key,
            revision,
            content_digest: digest,
        },
        record,
        created_at: fingerprint.created_at,
        order_sequence: fingerprint.sequence,
        turn_index: fingerprint.turn_index,
        owner,
        resident_bytes,
        attempt_turn_keys,
    })
}
fn require_current_scope(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
) -> Result<AgentIdentityRecord> {
    ensure!(
        !scope.agent_id.is_empty() && scope.identity_incarnation > 0,
        "invalid InputEvidence scope"
    );
    let row: Option<(String, String, String)> = tx
        .query_row(
            "SELECT agent_id, status, payload_json FROM agent_identities WHERE agent_id = ?1",
            [&scope.agent_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    let Some((agent, status, payload)) = row else {
        return Err(InputEvidenceSnapshotError::RetiredScope.into());
    };
    let identity = super::repositories::decode_agent_identity_payload(&payload)?;
    ensure!(
        agent == scope.agent_id
            && identity.agent_id == agent
            && identity.incarnation > 0
            && serde_json::to_value(&identity.status)?.as_str() == Some(status.as_str()),
        "InputEvidence identity normalized/payload projection mismatch"
    );
    if identity.incarnation != scope.identity_incarnation
        || identity.status != AgentRegistryStatus::Active
    {
        return Err(InputEvidenceSnapshotError::RetiredScope.into());
    }
    Ok(identity)
}
pub(crate) fn require_original_input_recovery_scope(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
) -> Result<ContextScopeFacts> {
    let facts = ContextDurableRead::new(tx, &scope.agent_id).scope_facts()?;
    validate_original_input_recovery_scope(&facts, scope)?;
    Ok(facts)
}

fn validate_original_input_recovery_scope(
    facts: &ContextScopeFacts,
    scope: &InputEvidenceScope,
) -> Result<()> {
    ensure!(
        facts
            .identity
            .as_ref()
            .is_some_and(|identity| identity.agent_id == scope.agent_id
                && identity.incarnation == scope.identity_incarnation
                && matches!(
                    identity.status,
                    AgentRegistryStatus::Active | AgentRegistryStatus::Deleting
                )),
        "original input recovery requires its current non-deleted incarnation"
    );
    Ok(())
}
fn binding_on(tx: &Transaction<'_>, scope: &InputEvidenceScope) -> Result<Binding> {
    let (mode,seed):(String,Option<String>)=tx.query_row("SELECT mode,seed_id FROM agent_episode_continuity WHERE agent_id=?1 AND identity_incarnation=?2 AND policy_version=1",params![scope.agent_id,i64::try_from(scope.identity_incarnation)?],|r|Ok((r.get(0)?,r.get(1)?)))?;
    ensure!(
        (mode == "fresh_empty" && seed.is_none()) || (mode == "legacy_adopted" && seed.is_some()),
        "invalid input continuity binding"
    );
    if let Some(seed_id) = seed.as_deref() {
        let(import_required,sealed):(bool,bool)=tx.query_row("SELECT import_required,EXISTS(SELECT 1 FROM episode_continuity_imports i WHERE i.seed_id=s.seed_id) FROM episode_continuity_seeds s WHERE s.seed_id=?1",[seed_id],|r|Ok((r.get(0)?,r.get(1)?)))?;
        ensure!(
            !import_required || sealed,
            "input evidence legacy import is not sealed"
        );
    }
    Ok(Binding { seed_id: seed })
}
fn bounded_body_digest(
    tx: &Transaction<'_>,
    agent: &str,
    key: &Key,
    fingerprint: &Fingerprint,
) -> Result<String> {
    Ok(prepare_attribution::hash(
        bounded_body_payload(tx, agent, key, fingerprint)?.as_bytes(),
    ))
}
fn bounded_body_payload(
    tx: &Transaction<'_>,
    agent: &str,
    key: &Key,
    _fingerprint: &Fingerprint,
) -> Result<String> {
    payload_on(tx, agent, key)?.context("qualified input body missing")
}
fn requires_frozen_body_digest(key: &Key, fingerprint: &Fingerprint) -> bool {
    key.family != Family::ToolExecution && fingerprint.content_hash.is_none()
}
/// Completion edges have already qualified the exact raw digest. Brief bodies
/// are trusted as persisted rows; non-Brief sources keep the mismatch error.
pub(super) fn validate_completion_payload_hash_tx(
    key: &Key,
    payload: &str,
    hash: Option<&str>,
) -> Result<()> {
    if key.family == Family::Brief {
        // Brief rows are trusted as persisted; completion sources do not
        // re-prove their content_hash on read.
        return Ok(());
    }
    if hash.is_none() || hash == Some(super::evidence::content_hash(payload).as_str()) {
        return Ok(());
    }
    anyhow::bail!("completion source canonical hash differs from its body");
}
fn validate_canonical_payload_digest(
    scope: &InputEvidenceScope,
    key: &Key,
    fingerprint: &Fingerprint,
    actual: &str,
) -> Result<()> {
    if key.family == Family::Brief {
        // Brief rows are trusted as persisted; read paths do not re-prove
        // their content_hash.
        return Ok(());
    }
    if let Some(hash) = fingerprint.content_hash.as_deref() {
        if normalized_payload_digest(hash)? != actual {
            return Err(InputEvidenceSnapshotError::needs_preparation(scope, &key.id).into());
        }
    }
    Ok(())
}
/// Finite optional selection observes canonical Turn presence directly.
pub(crate) fn optional_turn_present_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    id: &str,
) -> Result<bool> {
    let key = Key::new(Family::Turn, id);
    Ok(canonical_input::revision_on(tx, scope, &key)?.is_some()
        && canonical_input::prune_revision_on(tx, scope, &key)?.is_none())
}

fn normalized_payload_digest(hash: &str) -> Result<String> {
    let digest = hash
        .strip_prefix("sha256:")
        .context("canonical content hash has an unknown algorithm")?;
    ensure!(
        digest.len() == 64
            && digest
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)),
        "canonical content hash is not a SHA256 digest"
    );
    Ok(digest.to_owned())
}
fn bytes_digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

/// Validate a qualified Message/Turn loan against actual bytes, not just the
/// stored hash column. SQLite owns this borrowed payload for the whole hash.
pub(crate) fn qualified_source_body_matches_tx(
    tx: &Transaction<'_>,
    accepted: &QualifiedInputEvidence,
) -> Result<bool> {
    let locator = &accepted.locator;
    let sql = match &accepted.record {
        PreparedInputEvidence::Message(message)
            if locator.key.family == Family::Message
                && message.id == locator.key.id
                && message.agent_id == locator.scope.agent_id =>
        {
            "SELECT payload_json,content_hash FROM messages
             WHERE agent_id=?1 AND evidence_id=?2 AND message_id=?2 LIMIT 2"
        }
        PreparedInputEvidence::Turn(turn)
            if locator.key.family == Family::Turn
                && turn.turn_id == locator.key.id
                && turn.agent_id == locator.scope.agent_id =>
        {
            "SELECT payload_json,NULL FROM turn_records
             WHERE agent_id=?1 AND turn_id=?2 LIMIT 2"
        }
        _ => return Ok(false),
    };
    let mut statement = tx.prepare_cached(sql)?;
    let mut rows = statement.query(params![locator.scope.agent_id, locator.key.id])?;
    let Some(row) = rows.next()? else {
        return Ok(false);
    };
    let actual = prepare_attribution::hash(row.get_ref(0)?.as_str()?.as_bytes());
    let hash = row.get_ref(1)?;
    let canonical = match hash {
        rusqlite::types::ValueRef::Null => true,
        _ => normalized_payload_digest(hash.as_str()?)? == actual,
    };
    Ok(canonical && actual == locator.content_digest && rows.next()?.is_none())
}

/// Explicit final-product loan. Membership and the canonical digest come from
/// the accepted cut; this never qualifies a missing body or imports a new one.
pub(crate) fn qualified_tool_body_on(
    connection: &rusqlite::Connection,
    accepted: &QualifiedInputEvidence,
) -> Result<ToolExecutionRecord> {
    let PreparedInputEvidence::ToolExecution(projected) = &accepted.record else {
        anyhow::bail!("RunOnce product loan requires accepted Tool membership");
    };
    let locator = &accepted.locator;
    ensure!(
        locator.key.family == Family::ToolExecution
            && locator.key.id == projected.id
            && locator.scope.agent_id == projected.agent_id,
        "RunOnce product Tool membership differs"
    );
    let sql = "SELECT payload_json FROM tool_executions
        WHERE agent_id=?1 AND evidence_id=?2 AND identity_incarnation=?3
          AND input_evidence_revision=?4
          AND NOT EXISTS(SELECT 1 FROM input_evidence_prune_tombstones
              WHERE agent_id=?1 AND identity_incarnation=?3
                AND family='tool_execution' AND record_id=?2)";
    let mut statement = connection.prepare(sql)?;
    let mut rows = statement.query(params![
        locator.scope.agent_id,
        locator.key.id,
        locator.scope.identity_incarnation,
        locator.revision,
    ])?;
    let row = rows
        .next()?
        .context("RunOnce accepted Tool body is unavailable")?;
    let payload = row.get_ref(0)?.as_str()?;
    ensure!(
        prepare_attribution::hash(payload.as_bytes()) == locator.content_digest,
        "RunOnce accepted Tool body digest changed"
    );
    let record: ToolExecutionRecord = serde_json::from_str(payload)?;
    ensure!(
        project_tool_record(&record)? == *projected,
        "RunOnce accepted Tool projection changed"
    );
    Ok(record)
}
fn table(family: Family) -> (&'static str, &'static str) {
    match family {
        Family::Message => ("messages", "evidence_id"),
        Family::Turn => ("turn_records", "turn_id"),
        Family::ToolExecution => ("tool_executions", "evidence_id"),
        Family::Brief => ("briefs", "evidence_id"),
        Family::Transcript => ("transcript_entries", "evidence_id"),
        Family::Attempt => ("execution_protocol_attempts", "attempt_id"),
        Family::Outcome => ("execution_protocol_outcomes", "outcome_id"),
        Family::WorkExecution => ("execution_protocol_work_items", "work_item_id"),
    }
}
fn payload_on(tx: &rusqlite::Connection, agent: &str, key: &Key) -> Result<Option<String>> {
    let (table, id) = table(key.family);
    let payload: Option<String> = tx
        .query_row(
            &format!("SELECT payload_json FROM {table} WHERE agent_id=?1 AND {id}=?2"),
            params![agent, key.id],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(payload) = &payload {
        // Family attribution: one body load and its byte size. The Tool
        // family never materializes bodies here; it is counted at its
        // bounded projection site instead.
        prepare_attribution::count(
            prepare_attribution::family_stage(key.family),
            payload.len() as u64,
        );
        prepare_attribution::record_family_load(key.family, payload.len() as u64);
    }
    Ok(payload)
}
/// Original fixed actor only. This freezes a source header/body version; it
/// does not mint a current alias or ordinary read authority.
pub(in crate::runtime_db) fn fixed_task_query_message_on(
    connection: &rusqlite::Connection,
    agent: &str,
    id: &str,
) -> Result<(crate::types::MessageEnvelope, String, String)> {
    let key = Key::new(Family::Message, id);
    let mut fingerprint =
        fingerprint_on(connection, agent, &key)?.context("fixed Task query Message missing")?;
    let raw =
        payload_on(connection, agent, &key)?.context("fixed Task query Message body missing")?;
    let message = crate::runtime_db::repositories::decode_message_payload(&raw)?;
    ensure!(
        message.id == id
            && message.agent_id == agent
            && message.message_seq == fingerprint.sequence
            && (crate::runtime_db::repositories::timestamp(message.created_at)
                == fingerprint.created_at
                // Older rows can retain exact sub-millisecond RFC3339 timestamps.
                || DateTime::parse_from_rfc3339(&fingerprint.created_at)
                    .is_ok_and(|stored| stored == message.created_at)),
        "fixed Task query Message normalized header differs"
    );
    let digest = bytes_digest(raw.as_bytes());
    // Match the original Input seed representation: a canonical hash already
    // proves the body; unhashed legacy rows need the independent frozen digest.
    if requires_frozen_body_digest(&key, &fingerprint) {
        fingerprint.frozen_payload_digest = Some(digest.clone());
    }
    Ok((message, digest, serde_json::to_string(&fingerprint)?))
}
fn fingerprint_on(
    tx: &rusqlite::Connection,
    agent: &str,
    key: &Key,
) -> Result<Option<Fingerprint>> {
    let mut timer = crate::diagnostics::attribution::INPUT_PREPARE_FINGERPRINT_READ.start();
    let (table, id) = table(key.family);
    let (hash,seq,index,created,owner_kind,owner_id,revision)=match key.family {
 Family::Turn=>("NULL","NULL","r.turn_index","r.created_at","r.owner_kind","r.owner_id","'canonical_body'"),
 Family::Message=>("r.content_hash","r.message_seq","NULL","r.created_at","NULL","NULL","'canonical_body'"),
 Family::Transcript=>("r.content_hash","r.transcript_seq","NULL","r.created_at","NULL","NULL","'canonical_body'"),
 Family::ToolExecution=>("r.content_hash","NULL","NULL","r.created_at","NULL","NULL","'canonical_body'"),
 Family::Brief=>("r.content_hash","NULL","NULL","r.created_at","NULL","NULL","CAST(COALESCE(r.created_event_seq,0) AS TEXT)"),
 Family::Attempt=>("NULL","NULL","NULL","COALESCE(json_extract(r.payload_json,'$.admitted_at'),'')","NULL","NULL","r.lifecycle_state||':'||r.source_generation||':'||COALESCE(r.terminal_outcome_id,'')||':'||COALESCE(r.recovery_of_attempt_id,'')"),
 Family::Outcome=>("NULL","NULL","NULL","COALESCE(json_extract(r.payload_json,'$.created_at'),'')","NULL","NULL","r.attempt_id"),
 Family::WorkExecution=>("NULL","NULL","NULL","''","NULL","NULL","r.source_revision||':'||r.generation||':'||r.lifecycle_state"),
 };
    let related_turn = match key.family {
        Family::Transcript => "r.turn_id",
        Family::Message => "(SELECT a.turn_id FROM conversation_input_assignments a WHERE a.agent_id=r.agent_id AND a.message_id=r.evidence_id)",
        _ => "NULL",
    };
    let sql=format!("SELECT {hash},{seq},{index},{created},{owner_kind},{owner_id},{revision},length(CAST(r.payload_json AS BLOB)),{related_turn} FROM {table} r WHERE r.agent_id=?1 AND r.{id}=?2");
    let fingerprint: Result<Option<Fingerprint>> = tx
        .query_row(&sql, params![agent, key.id], |r| {
            Ok((
                r.get::<_, Option<String>>(0)?,
                r.get::<_, Option<i64>>(1)?,
                r.get::<_, Option<i64>>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, Option<String>>(4)?,
                r.get::<_, Option<String>>(5)?,
                r.get::<_, String>(6)?,
                r.get::<_, i64>(7)?,
                r.get::<_, Option<String>>(8)?,
            ))
        })
        .optional()?
        .map(
            |(
                content_hash,
                sequence,
                turn_index,
                created_at,
                owner_kind,
                owner_id,
                revision_marker,
                payload_bytes,
                related_turn_id,
            )| {
                Ok(Fingerprint {
                    content_hash,
                    sequence: sequence.map(u64::try_from).transpose()?,
                    turn_index: turn_index.map(u64::try_from).transpose()?,
                    created_at,
                    owner_kind,
                    owner_id,
                    revision_marker,
                    payload_bytes: usize::try_from(payload_bytes)?,
                    related_turn_id,
                    frozen_payload_digest: None,
                })
            },
        )
        .transpose();
    if matches!(&fingerprint, Ok(Some(_))) {
        timer.rows(1);
    }
    fingerprint
}
fn window_query(
    selector: &InputWindowSelector,
) -> (Family, String, String, Vec<rusqlite::types::Value>) {
    let mut values = Vec::new();
    let (family,filter,order)=match selector {
 InputWindowSelector::GlobalTurns=>(Family::Turn,"1".to_owned(),"r.turn_index DESC,r.created_at DESC,r.turn_id ASC"),
 InputWindowSelector::OwnerTurns{owner}=>{let(kind,id)=owner.index_parts();values.push(rusqlite::types::Value::Text(kind.into()));values.push(id.map_or(rusqlite::types::Value::Null,|id|rusqlite::types::Value::Text(id.into())));(Family::Turn,"r.owner_kind=?3 AND r.owner_id IS ?4".into(),"r.turn_index DESC,r.created_at DESC,r.turn_id ASC")},
 InputWindowSelector::RecentBriefs=>(Family::Brief,"1".into(),"r.created_at DESC,r.evidence_id DESC"),
 InputWindowSelector::RecentTools=>(Family::ToolExecution,"1".into(),"r.created_at DESC,r.evidence_id DESC"),
 InputWindowSelector::RecentTranscript=>(Family::Transcript,"1".into(),"COALESCE(r.transcript_seq,9223372036854775807) DESC,r.created_at DESC,r.evidence_id ASC"),
 InputWindowSelector::TrustedOperator=>(Family::Message,"r.message_seq IS NOT NULL
     AND CASE WHEN json_valid(r.payload_json) THEN
       json_extract(r.payload_json,'$.authority_class') IN ('operator_instruction','trusted_operator')
       AND json_extract(r.payload_json,'$.origin.kind')='operator'
     ELSE 0 END".into(),"r.message_seq DESC,r.created_at DESC,r.evidence_id DESC"),
 };
    (family, filter, order.into(), values)
}
fn raw_window_keys(
    tx: &Transaction<'_>,
    agent: &str,
    selector: &InputWindowSelector,
    limit: usize,
) -> Result<Vec<Key>> {
    let (family, filter, order, extra) = window_query(selector);
    let (table, id) = table(family);
    let mut values = vec![
        rusqlite::types::Value::Text(agent.into()),
        rusqlite::types::Value::Integer(i64::try_from(limit)?),
    ];
    values.extend(extra);
    let sql = format!(
        "SELECT r.{id} FROM {table} r WHERE r.agent_id=?1 AND {filter} ORDER BY {order} LIMIT ?2"
    );
    let mut statement = tx.prepare(&sql)?;
    let rows = statement.query_map(rusqlite::params_from_iter(values), |r| {
        r.get::<_, String>(0)
    })?;
    rows.map(|row| Ok(Key::new(family, row?))).collect()
}
fn qualified_window_keys(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    _binding: &Binding,
    selector: &InputWindowSelector,
    limit: usize,
) -> Result<Vec<Key>> {
    let (family, sql, values) = qualified_window_query(scope, selector, limit)?;
    let mut statement = tx.prepare(&sql)?;
    let rows = statement.query_map(rusqlite::params_from_iter(values), |r| {
        r.get::<_, String>(0)
    })?;
    rows.map(|row| Ok(Key::new(family, row?))).collect()
}

fn qualified_window_query(
    scope: &InputEvidenceScope,
    selector: &InputWindowSelector,
    limit: usize,
) -> Result<(Family, String, Vec<rusqlite::types::Value>)> {
    let (family, filter, order, extra) = window_query(selector);
    // Keep the guarded partial-index predicate visible. History is not an
    // implicit claim; pending and rejected sources still require exact roots.
    let filter = if matches!(selector, InputWindowSelector::TrustedOperator) {
        format!(
            "{filter} AND NOT EXISTS(
               SELECT 1 FROM queue_entries q WHERE q.message_id=r.evidence_id
                 AND q.status IN ('queued','interrupted','quarantined','withdrawn')
             )"
        )
    } else {
        filter
    };
    let (table, id) = table(family);
    let mut values = vec![
        rusqlite::types::Value::Text(scope.agent_id.clone()),
        rusqlite::types::Value::Integer(i64::try_from(limit)?),
    ];
    values.extend(extra);
    let inc = values.len() + 1;
    values.push(rusqlite::types::Value::Integer(i64::try_from(
        scope.identity_incarnation,
    )?));
    let family_name = family.as_str();
    let sql = format!(
        "SELECT r.{id} FROM {table} r
         WHERE r.agent_id=?1 AND r.identity_incarnation=?{inc} AND {filter}
           AND NOT EXISTS(SELECT 1 FROM input_evidence_prune_tombstones t
             WHERE t.agent_id=r.agent_id AND t.identity_incarnation=r.identity_incarnation
               AND t.family='{family_name}' AND t.record_id=r.{id})
         ORDER BY {order} LIMIT ?2"
    );
    Ok((family, sql, values))
}

/// Canonical attachment address; this observation does not grant membership.
fn actual_input_turn_on(
    tx: &Transaction<'_>,
    agent: &str,
    message_id: &str,
) -> Result<Option<String>> {
    Ok(tx.query_row("SELECT turn_id FROM conversation_input_assignments WHERE agent_id=?1 AND message_id=?2",
        params![agent,message_id],|row|row.get(0)).optional()?)
}
/// A canonical claim can reserve a Turn before its body is born. This finite
/// absence does not qualify a body or manufacture a retention tombstone.
fn present_input_turn_on(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    message_id: &str,
) -> Result<Option<String>> {
    let Some(turn) = actual_input_turn_on(tx, &scope.agent_id, message_id)? else {
        return Ok(None);
    };
    if optional_turn_present_tx(tx, scope, &turn)? {
        Ok(Some(turn))
    } else {
        Ok(None)
    }
}
/// SQL scalar equivalent of `wake_contract::agent_message_reply_reference`.
/// No arbitrary body text or untrusted metadata reference grants membership.
fn task_reply_reference_on(tx: &Transaction<'_>, agent: &str, id: &str) -> Result<Option<String>> {
    Ok(tx.query_row("SELECT json_extract(payload_json,'$.metadata.task_detail.message_id') FROM messages
        WHERE agent_id=?1 AND evidence_id=?2
        AND json_extract(payload_json,'$.kind')='task_result'
        AND json_extract(payload_json,'$.delivery_surface')='task_rejoin'
        AND json_extract(payload_json,'$.admission_context')='runtime_owned'
        AND json_extract(payload_json,'$.authority_class')='runtime_instruction'
        AND json_extract(payload_json,'$.origin.kind')='task'
        AND json_extract(payload_json,'$.origin.task_id')=json_extract(payload_json,'$.task_id')
        AND json_extract(payload_json,'$.metadata.task_id')=json_extract(payload_json,'$.task_id')
        AND json_extract(payload_json,'$.metadata.task_kind')=?3
        AND json_extract(payload_json,'$.metadata.task_status')='completed'
        AND json_extract(payload_json,'$.metadata.task_detail.reply_content_source')='original_message'",
        params![agent,id,crate::types::AGENT_MESSAGE_WAIT_TASK_KIND],|row|row.get(0)).optional()?.flatten())
}
fn qualified_turn_transcript_keys<'a>(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    turns: impl Iterator<Item = &'a String>,
) -> Result<BTreeMap<String, BTreeSet<Key>>> {
    let ids: Vec<_> = turns.collect();
    // Empty sets are positive coverage, not missing relations.
    let mut result: BTreeMap<_, _> = ids
        .iter()
        .map(|id| ((*id).clone(), BTreeSet::new()))
        .collect();
    for chunk in ids.chunks(INPUT_PREPARE_PREFETCH_BATCH_SIZE) {
        let placeholders = build_placeholders(3, chunk.len());
        let mut statement = tx.prepare(&format!(
            "SELECT e.turn_id,e.evidence_id FROM transcript_entries e
         WHERE e.agent_id=?1 AND e.identity_incarnation=?2 AND e.turn_id IN ({placeholders})
           AND NOT EXISTS(SELECT 1 FROM input_evidence_prune_tombstones t
             WHERE t.agent_id=e.agent_id AND t.identity_incarnation=e.identity_incarnation
               AND t.family='transcript' AND t.record_id=e.evidence_id)"
        ))?;
        statement.raw_bind_parameter(1, &scope.agent_id)?;
        statement.raw_bind_parameter(2, scope.identity_incarnation)?;
        for (i, id) in chunk.iter().enumerate() {
            statement.raw_bind_parameter(i + 3, id)?;
        }
        let mut rows = statement.raw_query();
        while let Some(row) = rows.next()? {
            let turn: String = row.get(0)?;
            result
                .get_mut(&turn)
                .context("unexpected transcript turn")?
                .insert(Key::new(Family::Transcript, row.get::<_, String>(1)?));
        }
    }
    Ok(result)
}

/// Check the original operator admission evidence in the recovery writer's
/// read view. A warm Input snapshot can predate an unacknowledged SQL change.
pub(crate) fn validate_live_recovery_operator_evidence_tx<'a>(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    attachment_turns: &BTreeSet<String>,
    operator_inputs: impl Iterator<Item = &'a String>,
) -> Result<()> {
    let mut keys: BTreeSet<_> = operator_inputs
        .map(|id| Key::new(Family::Message, id))
        .collect();
    if keys.is_empty() {
        return Ok(());
    }
    keys.extend(
        qualified_turn_transcript_keys(tx, scope, attachment_turns.iter())?
            .into_values()
            .flatten(),
    );
    for key in keys {
        let revision = canonical_input::revision_on(tx, scope, &key)?;
        let tombstone = canonical_input::prune_revision_on(tx, scope, &key)?;
        if revision.is_none() && tombstone.is_some() {
            continue;
        }
        ensure!(
            revision.is_some() && tombstone.is_none(),
            InputEvidenceSnapshotError::needs_preparation(scope, &key.id)
        );
        let fingerprint = fingerprint_on(tx, &scope.agent_id, &key)?
            .ok_or_else(|| InputEvidenceSnapshotError::needs_preparation(scope, &key.id))?;
        if bounded_body_digest(tx, &scope.agent_id, &key, &fingerprint)
            .and_then(|digest| {
                validate_canonical_payload_digest(scope, &key, &fingerprint, &digest)
            })
            .is_err()
        {
            observed_projection_drift(&key.id);
        }
    }
    Ok(())
}

fn qualified_live_protocol_keys(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    _binding: &Binding,
    _limit: usize,
) -> Result<Vec<Key>> {
    let mut result = Vec::new();
    for (family, filter) in [
        // Interrupted and protocol-violation Attempts are terminal history.
        // Pending inputs and recovery selectors name any needed predecessors.
        (Family::Attempt, "r.lifecycle_state='open'"),
        (Family::WorkExecution, "r.lifecycle_state!='terminal'"),
    ] {
        let (table, id) = table(family);
        let sql = format!(
            "SELECT r.{id} FROM {table} r
            WHERE r.agent_id=?1 AND r.identity_incarnation=?2 AND {filter}
              AND NOT EXISTS(SELECT 1 FROM input_evidence_prune_tombstones t
                  WHERE t.agent_id=r.agent_id AND t.identity_incarnation=r.identity_incarnation
                    AND t.family='{}' AND t.record_id=r.{id}) ORDER BY r.{id}",
            family.as_str()
        );
        let mut statement = tx.prepare(&sql)?;
        let rows = statement
            .query_map(params![scope.agent_id, scope.identity_incarnation], |r| {
                r.get::<_, String>(0)
            })?;
        for row in rows {
            result.push(Key::new(family, row?));
        }
    }
    Ok(result)
}
fn extend_metadata_selection(
    selected: &mut BTreeSet<Key>,
    bytes: &mut usize,
    keys: impl IntoIterator<Item = Key>,
) -> Result<()> {
    for key in keys {
        if !selected.contains(&key) {
            let next_bytes = bytes
                .saturating_add(key.id.len())
                .saturating_add(key.family.as_str().len());

            selected.insert(key);
            *bytes = next_bytes;
        }
    }
    Ok(())
}
fn admit_metadata_key(selected: &mut BTreeSet<Key>, pending: &mut VecDeque<Key>, key: Key) {
    if selected.insert(key.clone()) {
        pending.push_back(key);
    }
}
/// Metadata-only BFS follows the same typed lineage edges needed by actual
/// input/evidence consumers. It never scans arbitrary body strings, and for the
/// frozen upgrade/import boundary it walks the complete closure to convergence:
/// historical depth or size is never a reason to truncate or fail. Online
/// snapshot reads keep their own strict reference/lineage depth limits.
fn metadata_closure(
    tx: &Transaction<'_>,
    agent: &str,
    roots: BTreeSet<Key>,
    captured_tables: Option<&BTreeSet<String>>,
) -> Result<BTreeSet<Key>> {
    let mut selected = BTreeSet::new();
    let mut pending = VecDeque::new();
    for key in roots {
        admit_metadata_key(&mut selected, &mut pending, key);
    }
    while let Some(key) = pending.pop_front() {
        let (table, id) = table(key.family);
        if captured_tables.is_some_and(|tables| !tables.contains(table)) {
            continue;
        }
        let paths: &[(&str, Family, bool)] = match key.family {
            Family::Turn => &[
                ("$.input_message_ids", Family::Message, true),
                ("$.trigger.message_id", Family::Message, false),
                ("$.tool_execution_ids", Family::ToolExecution, true),
                ("$.produced_brief_ids", Family::Brief, true),
                ("$.replay.source_message_id", Family::Message, false),
                ("$.idle_input_batch.activation_id", Family::Attempt, false),
            ],
            Family::Brief => &[
                ("$.related_message_id", Family::Message, false),
                ("$.content_source.entry_id", Family::Transcript, false),
            ],
            Family::Message => &[],
            Family::Transcript => &[("$.related_message_id", Family::Message, false)],
            Family::Attempt => &[
                ("$.source_message_id", Family::Message, false),
                ("$.recovery_of_attempt_id", Family::Attempt, false),
                ("$.terminal_outcome_id", Family::Outcome, false),
                ("$.binding.work_item_id", Family::WorkExecution, false),
                (
                    "$.binding.attribution.work_item_id",
                    Family::WorkExecution,
                    false,
                ),
            ],
            Family::Outcome => &[("$.attempt_id", Family::Attempt, false)],
            Family::WorkExecution => &[("$.state.attempt_id", Family::Attempt, false)],
            Family::ToolExecution => &[],
        };
        for (path, family, array) in paths {
            let expression = if *array {
                format!("json_extract(payload_json,'{path}')")
            } else {
                format!("json_array(json_extract(payload_json,'{path}'))")
            };
            let value: Option<String> = tx
                .query_row(
                    &format!("SELECT {expression} FROM {table} WHERE agent_id=?1 AND {id}=?2"),
                    params![agent, key.id],
                    |r| r.get(0),
                )
                .optional()?
                .flatten();
            if let Some(value) = value {
                let ids: Vec<Option<String>> = serde_json::from_str(&value)?;
                for id in ids.into_iter().flatten() {
                    admit_metadata_key(&mut selected, &mut pending, Key::new(*family, id));
                }
            }
        }
        if key.family == Family::Message {
            if !captured_tables
                .is_some_and(|tables| !tables.contains("conversation_input_assignments"))
            {
                if let Some(turn) = actual_input_turn_on(tx, agent, &key.id)? {
                    admit_metadata_key(&mut selected, &mut pending, Key::new(Family::Turn, turn));
                }
            }
            if let Some(reply) = task_reply_reference_on(tx, agent, &key.id)? {
                admit_metadata_key(
                    &mut selected,
                    &mut pending,
                    Key::new(Family::Message, reply),
                );
            }
        }
        if key.family == Family::Attempt {
            let payload = payload_on(tx, agent, &key)?.context("fixed Attempt disappeared")?;
            let attempt: ExecutionAttempt = serde_json::from_str(&payload)?;
            let proof = attempt_turn::observe(tx, None, &attempt, None)?;
            for turn in proof.turn_keys {
                admit_metadata_key(&mut selected, &mut pending, turn);
            }
        }
        // Full transcript for selected/recovery Turns is part of the existing history
        // contract. Only IDs are frozen here, not provider/tool result bodies.
        if key.family == Family::Turn
            && !captured_tables.is_some_and(|tables| !tables.contains("transcript_entries"))
        {
            let mut statement=tx.prepare("SELECT evidence_id FROM transcript_entries WHERE agent_id=?1 AND turn_id=?2 ORDER BY transcript_seq,created_at,evidence_id")?;
            for row in statement.query_map(params![agent, key.id], |r| r.get::<_, String>(0))? {
                admit_metadata_key(
                    &mut selected,
                    &mut pending,
                    Key::new(Family::Transcript, row?),
                );
            }
        }
    }
    Ok(selected)
}
fn decode_canonical_on(
    tx: &Transaction<'_>,
    agent: &str,
    key: &Key,
    payload: &str,
) -> Result<CanonicalInputEvidence> {
    if key.family != Family::WorkExecution {
        return decode_canonical(key, payload, None);
    }
    let marker = fingerprint_on(tx, agent, key)?
        .context("WorkExecution metadata disappeared")?
        .revision_marker;
    decode_canonical_with_marker_on(tx, agent, key, payload, &marker)
}

fn decode_canonical_with_marker_on(
    tx: &Transaction<'_>,
    agent: &str,
    key: &Key,
    payload: &str,
    marker: &str,
) -> Result<CanonicalInputEvidence> {
    if key.family != Family::WorkExecution {
        return decode_canonical(key, payload, Some(marker));
    }
    let mut decode_timer = crate::diagnostics::attribution::INPUT_PREPARE_DECODE.start();
    decode_timer.rows(payload.len());
    let (record, legacy_projection) = holon_storage::execution::project_legacy_in_flight_work_item(
        tx, agent, &key.id, payload, marker,
    )?;
    if let Some(evidence) = legacy_projection {
        tracing::info!(
            agent_id = %evidence.agent_id,
            work_item_id = %evidence.work_item_id,
            lifecycle = %evidence.original_lifecycle,
            attempt_id = %evidence.attempt_id,
            matching_open_attempt = evidence.matching_open_attempt,
            wait_source = ?evidence.wait_source,
            wait_id = evidence.wait_id.as_deref(),
            generation_before = evidence.generation_before,
            generation_after = evidence.generation_after,
            "projected legacy in_flight work item from a pre-migration database"
        );
    }
    Ok(CanonicalInputEvidence::WorkExecution {
        work_item_id: key.id.clone(),
        record,
    })
}
fn decode_canonical(
    key: &Key,
    payload: &str,
    marker: Option<&str>,
) -> Result<CanonicalInputEvidence> {
    let mut decode_timer = crate::diagnostics::attribution::INPUT_PREPARE_DECODE.start();
    decode_timer.rows(payload.len());
    Ok(match key.family {
        Family::Message => CanonicalInputEvidence::Message(serde_json::from_str(payload)?),
        Family::Turn => CanonicalInputEvidence::Turn(serde_json::from_str(payload)?),
        Family::ToolExecution => {
            CanonicalInputEvidence::ToolExecution(serde_json::from_str(payload)?)
        }
        Family::Brief => CanonicalInputEvidence::Brief(serde_json::from_str(payload)?),
        Family::Transcript => CanonicalInputEvidence::Transcript(serde_json::from_str(payload)?),
        Family::Attempt => CanonicalInputEvidence::Attempt(serde_json::from_str(payload)?),
        Family::Outcome => CanonicalInputEvidence::Outcome(
            crate::runtime_db::outcome_reads::decode_outcome_payload(payload)?,
        ),
        Family::WorkExecution => {
            let marker = marker.context("WorkExecution decode requires a revision marker")?;
            CanonicalInputEvidence::WorkExecution {
                work_item_id: key.id.clone(),
                record: holon_storage::execution::decode_work_item_record_with_migration(
                    payload, marker,
                )?,
            }
        }
    })
}
fn prepare_record_on(
    tx: &Transaction<'_>,
    agent: &str,
    key: &Key,
    canonical: Option<CanonicalInputEvidence>,
) -> Result<PreparedInputEvidence> {
    if key.family == Family::ToolExecution {
        let projected = match canonical {
            Some(CanonicalInputEvidence::ToolExecution(actual)) => {
                ensure!(
                    actual.agent_id == agent && actual.id == key.id,
                    "Tool payload scope/ID mismatch"
                );
                project_tool_record(&actual)?
            }
            Some(_) => anyhow::bail!("wrong canonical Tool family"),
            None => tool_projection_on(tx, agent, &key.id)?,
        };
        // Tool bodies stay projected; count the family without body bytes.
        prepare_attribution::count(prepare_attribution::family_stage(Family::ToolExecution), 0);
        prepare_attribution::record_family_load(Family::ToolExecution, 0);
        return Ok(PreparedInputEvidence::ToolExecution(projected));
    }
    let canonical = match canonical {
        Some(record) => record,
        None => decode_canonical_on(
            tx,
            agent,
            key,
            &payload_on(tx, agent, key)?.context("prepared evidence payload missing")?,
        )?,
    };
    let record = match canonical {
        CanonicalInputEvidence::Message(x) => {
            ensure!(x.agent_id == agent, "message payload scope mismatch");
            PreparedInputEvidence::Message(x)
        }
        CanonicalInputEvidence::Turn(x) => {
            ensure!(x.agent_id == agent, "Turn payload scope mismatch");
            PreparedInputEvidence::Turn(x)
        }
        CanonicalInputEvidence::Brief(x) => {
            ensure!(x.agent_id == agent, "Brief payload scope mismatch");
            PreparedInputEvidence::Brief(x)
        }
        CanonicalInputEvidence::Transcript(x) => {
            ensure!(x.agent_id == agent, "transcript payload scope mismatch");
            PreparedInputEvidence::Transcript(x)
        }
        CanonicalInputEvidence::Attempt(x) => {
            ensure!(x.agent_id == agent, "attempt payload scope mismatch");
            PreparedInputEvidence::Attempt(x)
        }
        CanonicalInputEvidence::Outcome(x) => PreparedInputEvidence::Outcome(x),
        CanonicalInputEvidence::WorkExecution {
            work_item_id,
            record,
        } => PreparedInputEvidence::WorkExecution {
            work_item_id,
            record,
        },
        CanonicalInputEvidence::ToolExecution(_) => unreachable!("Tool projection handled above"),
    };
    ensure!(record.key() == *key, "evidence payload ID mismatch");
    Ok(record)
}
fn tool_projection_text_at(path: &str) -> String {
    format!("CASE WHEN json_type(payload_json,{path})='text' THEN json_extract(payload_json,{path}) END")
}

fn tool_projection_exit_status_at(path: &str) -> String {
    let field = format!("CASE WHEN json_type(payload_json,{path}||'.exit_status') IS NOT NULL THEN {path}||'.exit_status' ELSE {path}||'.exit_code' END");
    format!("CASE WHEN json_type(payload_json,{field})='integer' AND typeof(json_extract(payload_json,{field}))='integer' THEN json_extract(payload_json,{field}) END")
}

fn tool_projection_json_expr() -> String {
    let disposition = tool_projection_text_at("output_path||'.disposition'");
    let task_id = tool_projection_text_at("output_path||'.task_handle.task_id'");
    let exit_status = tool_projection_exit_status_at("output_path");
    let truncated = [
        "truncated",
        "initial_output_truncated",
        "stdout_truncated",
        "stderr_truncated",
        "output_truncated",
    ]
    .map(|field| format!("json_type(payload_json,output_path||'.{field}')='true'"))
    .join(" OR ");
    format!(
        "json_object(
            'id',evidence_id,'agent_id',agent_id,'work_item_id',work_item_id,'turn_id',turn_id,
            'turn_index',COALESCE(json_extract(payload_json,'$.turn_index'),0),
            'tool_name',json_extract(payload_json,'$.tool_name'),
            'created_at',json_extract(payload_json,'$.created_at'),
            'authority_class',COALESCE(json_extract(payload_json,'$.authority_class'),json_extract(payload_json,'$.trust')),
            'status',json_extract(payload_json,'$.status'),
            'summary',substr(COALESCE(json_extract(payload_json,'$.summary'),''),1,{TOOL_SUMMARY_CHARS}),
            'command',json_object(
                'command_preview',CASE WHEN json_type(payload_json,'$.input.cmd')='text' THEN
                    CASE WHEN length(CAST(json_extract(payload_json,'$.input.cmd') AS BLOB))>{MAX_COMMAND_PREVIEW_INPUT_BYTES}
                        THEN '{OVERSIZED_COMMAND_PREVIEW}' ELSE json_extract(payload_json,'$.input.cmd') END END,
                'disposition',{disposition},'task_id',{task_id},'exit_status',{exit_status},
                'has_output_evidence',json(CASE WHEN
                    json_type(payload_json,output_path||'.stdout_preview') IS NOT NULL OR
                    json_type(payload_json,output_path||'.stderr_preview') IS NOT NULL OR
                    json_type(payload_json,output_path||'.initial_output_preview') IS NOT NULL OR
                    json_type(payload_json,output_path||'.stdout_artifact') IS NOT NULL OR
                    json_type(payload_json,output_path||'.stderr_artifact') IS NOT NULL THEN 'true' ELSE 'false' END),
                'truncated',json(CASE WHEN {truncated} THEN 'true' ELSE 'false' END),
                'has_artifact',json(CASE WHEN
                    COALESCE(json_array_length(payload_json,output_path||'.artifacts'),0)>0 OR
                    json_type(payload_json,output_path||'.artifact') IS NOT NULL OR
                    json_type(payload_json,output_path||'.stdout_artifact') IS NOT NULL OR
                    json_type(payload_json,output_path||'.stderr_artifact') IS NOT NULL OR
                    json_type(payload_json,output_path||'.output_artifact') IS NOT NULL THEN 'true' ELSE 'false' END)),
            'batch_total',COALESCE(json_array_length(payload_json,'$.input.items'),0),
            'batch_succeeded',0,'batch_failed',0,'batch_promoted',0,'batch_unknown',0
        )"
    )
}

fn finalize_tool_projection_tx(
    tx: &Transaction<'_>,
    agent: &str,
    id: &str,
    json: &str,
) -> Result<ToolContextProjection> {
    let mut record: ToolContextProjection = serde_json::from_str(json).with_context(|| {
        format!("decoding tool_execution {id} context projection for agent {agent}")
    })?;
    record.command.command_preview = record
        .command
        .command_preview
        .as_deref()
        .map(safe_command_preview);
    if record.tool_name == "ExecCommandBatch" {
        let source = "WITH tool AS (
            SELECT *, CASE
                WHEN json_type(payload_json,'$.output.result') IS NOT NULL
                    THEN '$.output.result'
                WHEN json_type(payload_json,'$.output.envelope.result') IS NOT NULL
                    THEN '$.output.envelope.result'
                ELSE '$.output' END AS output_path
            FROM tool_executions WHERE agent_id=?1 AND evidence_id=?2
                AND COALESCE(json_extract(payload_json,'$.agent_id'),json_extract(payload_json,'$.session_id'))=?1
                AND json_extract(payload_json,'$.id')=?2
        )";
        let disposition = tool_projection_text_at("item_path||'.disposition'");
        let exit_status = tool_projection_exit_status_at("item_path");
        // Keep values in SQLite; even scalar or null items have no typed body.
        let sql = format!(
            "{source}, items AS (
                SELECT payload_json, CASE WHEN json_type(payload_json,j.fullkey||'.result') IS NOT NULL
                    THEN j.fullkey||'.result' ELSE j.fullkey END AS item_path
                FROM tool,json_each(payload_json,output_path||'.items') j
                WHERE json_type(payload_json,output_path||'.items')='array' LIMIT ?3
            ) SELECT {disposition},{exit_status} FROM items"
        );
        let mut statement = tx.prepare(&sql)?;
        let rows = statement.query_map(
            params![agent, id, i64::try_from(record.batch_total)?],
            |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, Option<i64>>(1)?)),
        )?;
        let mut seen = 0usize;
        for row in rows {
            let (disposition, status) = row?;
            seen += 1;
            if matches!(
                disposition.as_deref(),
                Some("promoted_to_task" | "already_running")
            ) {
                record.batch_promoted += 1
            } else {
                match status {
                    Some(0) => record.batch_succeeded += 1,
                    Some(_) => record.batch_failed += 1,
                    None => record.batch_unknown += 1,
                }
            }
        }
        record.batch_unknown += record.batch_total.saturating_sub(seen);
    }
    Ok(record)
}

/// Read only bounded scalar projections into Rust. SQLite may inspect a large
/// JSON value, but stdout/full input/output never become a retained Arc record.
fn tool_projection_on(
    tx: &Transaction<'_>,
    agent: &str,
    id: &str,
) -> Result<ToolContextProjection> {
    // Failed calls retain arbitrary JSON arguments/results. Match the writer's
    // Value accessors, including present-null precedence, without loading bodies.
    let source = "WITH tool AS (
        SELECT *, CASE
            WHEN json_type(payload_json,'$.output.result') IS NOT NULL
                THEN '$.output.result'
            WHEN json_type(payload_json,'$.output.envelope.result') IS NOT NULL
                THEN '$.output.envelope.result'
            ELSE '$.output' END AS output_path
        FROM tool_executions WHERE agent_id=?1 AND evidence_id=?2
            AND COALESCE(json_extract(payload_json,'$.agent_id'),json_extract(payload_json,'$.session_id'))=?1
            AND json_extract(payload_json,'$.id')=?2
    )";
    let projection = tool_projection_json_expr();
    let sql = format!("{source} SELECT {projection} FROM tool");
    let json: String = tx.query_row(&sql, params![agent, id], |r| r.get(0))?;
    finalize_tool_projection_tx(tx, agent, id, &json)
}

struct PrefetchedRow {
    fingerprint: Fingerprint,
    revision: Option<u64>,
    payload_json: Option<String>,
    tool_projection_json: Option<String>,
    cache_put: Option<(super::evidence_cache::VersionedEvidenceKey, u64)>,
}

enum PrefetchedRecord {
    Tombstoned,
    Missing,
    NeedsPreparation,
    CachedHit {
        entry: super::evidence_cache::CachedEvidenceEntry,
        related_turn_id: Option<String>,
    },
    Row(PrefetchedRow),
}

fn collect_prefetch_ids(
    first: &Key,
    pending: &VecDeque<(
        Key,
        usize,
        crate::runtime::completion_sources::CompletionInputPath,
    )>,
    records: &BTreeMap<Key, Arc<QualifiedInputEvidence>>,
    unavailable: &BTreeSet<Key>,
    prefetched: &BTreeMap<Key, PrefetchedRecord>,
    verified_base: Option<&ResidentInputEvidence>,
) -> Vec<String> {
    let mut ids = Vec::with_capacity(INPUT_PREPARE_PREFETCH_BATCH_SIZE.min(pending.len() + 1));
    let mut seen = BTreeSet::new();
    seen.insert(first.id.as_str());
    ids.push(first.id.clone());
    for (candidate, depth, _) in pending.iter().take(INPUT_PREPARE_PREFETCH_SCAN_LIMIT) {
        if ids.len() >= INPUT_PREPARE_PREFETCH_BATCH_SIZE {
            break;
        }
        if candidate.family != first.family || *depth > MAX_DEPTH {
            continue;
        }
        if records.contains_key(candidate)
            || unavailable.contains(candidate)
            || prefetched.contains_key(candidate)
            || verified_base.is_some_and(|base| {
                base.records_map().contains_key(candidate)
                    || base.coverage().unavailable.contains(candidate)
            })
        {
            continue;
        }
        if seen.insert(candidate.id.as_str()) {
            ids.push(candidate.id.clone());
        }
    }
    ids
}

fn build_placeholders(start_index: usize, count: usize) -> String {
    (start_index..start_index + count)
        .map(|index| format!("?{index}"))
        .collect::<Vec<_>>()
        .join(",")
}

/// Batch-load tombstones, scope ownership revision, fingerprint metadata, and
/// body/projection for up to `INPUT_PREPARE_PREFETCH_BATCH_SIZE` keys of one
/// family. When `cache` is active (`PRAGMA query_only = ON`), probes
/// `VersionedEvidenceCache` after reading lightweight headers/version tokens and
/// only fetches `payload_json` or SQLite tool projections for cache misses.
fn prefetch_family_batch_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    family: Family,
    ids: &[String],
    active_cache: Option<&super::evidence_cache::ActiveEvidenceCacheContext>,
    prefetched: &mut BTreeMap<Key, PrefetchedRecord>,
) -> Result<()> {
    if ids.is_empty() {
        return Ok(());
    }
    let mut timer = crate::diagnostics::attribution::INPUT_PREPARE_FINGERPRINT_READ.start();

    // 1. Batched tombstone lookup for this family chunk.
    let tombstone_placeholders = build_placeholders(4, ids.len());
    let tombstone_sql = format!(
        "SELECT record_id FROM input_evidence_prune_tombstones
         WHERE agent_id=?1 AND identity_incarnation=?2 AND family=?3
           AND record_id IN ({tombstone_placeholders})"
    );
    let mut tombstone_values = Vec::with_capacity(ids.len() + 3);
    tombstone_values.push(rusqlite::types::Value::Text(scope.agent_id.clone()));
    tombstone_values.push(rusqlite::types::Value::Integer(i64::try_from(
        scope.identity_incarnation,
    )?));
    tombstone_values.push(rusqlite::types::Value::Text(family.as_str().to_owned()));
    tombstone_values.extend(ids.iter().cloned().map(rusqlite::types::Value::Text));
    let mut tombstoned = BTreeSet::new();
    {
        let mut statement = tx.prepare(&tombstone_sql)?;
        let rows = statement.query_map(rusqlite::params_from_iter(tombstone_values), |row| {
            row.get::<_, String>(0)
        })?;
        for row in rows {
            tombstoned.insert(row?);
        }
    }

    let mut live_ids = Vec::with_capacity(ids.len().saturating_sub(tombstoned.len()));
    for id in ids {
        if tombstoned.contains(id) {
            prefetched.insert(Key::new(family, id), PrefetchedRecord::Tombstoned);
        } else {
            live_ids.push(id.as_str());
        }
    }
    if live_ids.is_empty() {
        return Ok(());
    }

    // WorkExecution rows are tiny (~0-5 per agent) and legacy `in_flight`
    // projection inspects open Attempts dynamically, so Phase 1 keeps them on
    // the direct uncached path.
    if let Some(ctx) =
        active_cache.filter(|ctx| ctx.cache.is_enabled() && family != Family::WorkExecution)
    {
        if let Ok(fetched_rows) =
            prefetch_family_batch_cached_tx(tx, scope, family, &live_ids, ctx, prefetched)
        {
            if fetched_rows > 0 {
                timer.rows(fetched_rows);
            }
            for id in live_ids {
                prefetched
                    .entry(Key::new(family, id))
                    .or_insert(PrefetchedRecord::Missing);
            }
            return Ok(());
        }
    }

    let fetched_rows = prefetch_family_batch_uncached_tx(tx, scope, family, &live_ids, prefetched)?;
    if fetched_rows > 0 {
        timer.rows(fetched_rows);
    }
    for id in live_ids {
        let key = Key::new(family, id);
        prefetched.entry(key).or_insert(PrefetchedRecord::Missing);
    }
    Ok(())
}

fn prefetch_family_batch_cached_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    family: Family,
    live_ids: &[&str],
    active_cache: &super::evidence_cache::ActiveEvidenceCacheContext,
    prefetched: &mut BTreeMap<Key, PrefetchedRecord>,
) -> Result<usize> {
    use super::evidence_cache::{EvidenceBodyVersion, VersionedEvidenceKey};

    let cache = active_cache.cache.as_ref();
    let read_gen = active_cache.read_gen;
    let row_placeholders = build_placeholders(3, live_ids.len());
    let mut row_values = Vec::with_capacity(live_ids.len() + 2);
    row_values.push(rusqlite::types::Value::Text(scope.agent_id.clone()));
    row_values.push(rusqlite::types::Value::Integer(i64::try_from(
        scope.identity_incarnation,
    )?));
    row_values.extend(
        live_ids
            .iter()
            .map(|id| rusqlite::types::Value::Text((*id).to_owned())),
    );

    let mut fetched_rows = 0usize;

    if family == Family::ToolExecution {
        let header_sql = format!(
            "SELECT
                r.evidence_id,
                r.content_hash,
                r.created_at,
                CASE WHEN r.identity_incarnation=?2 THEN r.input_evidence_revision ELSE NULL END
             FROM tool_executions r
             WHERE r.agent_id=?1 AND r.evidence_id IN ({row_placeholders})"
        );
        let mut misses: Vec<(
            String,
            Option<String>,
            String,
            u64,
            Option<(VersionedEvidenceKey, u64)>,
        )> = Vec::new();
        {
            let mut stmt = tx.prepare(&header_sql)?;
            let rows = stmt.query_map(rusqlite::params_from_iter(row_values), |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, Option<u64>>(3)?,
                ))
            })?;
            for row in rows {
                let (id, content_hash, created_at, revision) = row?;
                fetched_rows += 1;
                let Some(rev) = revision else {
                    prefetched.insert(
                        Key::new(Family::ToolExecution, id),
                        PrefetchedRecord::NeedsPreparation,
                    );
                    continue;
                };
                let cache_key = content_hash.as_ref().map(|hash| VersionedEvidenceKey {
                    agent_id: scope.agent_id.clone(),
                    identity_incarnation: scope.identity_incarnation,
                    family: Family::ToolExecution,
                    record_id: id.clone(),
                    version: EvidenceBodyVersion::Hashed {
                        input_evidence_revision: rev,
                        content_hash: hash.clone(),
                        sequence: None,
                        created_at: created_at.clone(),
                        transcript_turn_id: None,
                    },
                });
                if let Some(ref ck) = cache_key {
                    if let Some(entry) = cache.get(ck) {
                        prefetched.insert(
                            Key::new(Family::ToolExecution, id),
                            PrefetchedRecord::CachedHit {
                                entry,
                                related_turn_id: None,
                            },
                        );
                        continue;
                    }
                }
                misses.push((
                    id,
                    content_hash,
                    created_at,
                    rev,
                    cache_key.map(|ck| (ck, read_gen)),
                ));
            }
        }

        if !misses.is_empty() {
            let miss_placeholders = build_placeholders(2, misses.len());
            let mut miss_values = Vec::with_capacity(misses.len() + 1);
            miss_values.push(rusqlite::types::Value::Text(scope.agent_id.clone()));
            miss_values.extend(
                misses
                    .iter()
                    .map(|(id, _, _, _, _)| rusqlite::types::Value::Text(id.clone())),
            );
            let projection = tool_projection_json_expr();
            let miss_sql = format!(
                "WITH tool AS (
                    SELECT
                        r.evidence_id,
                        r.agent_id,
                        r.work_item_id,
                        r.turn_id,
                        r.payload_json,
                        CASE
                            WHEN json_type(r.payload_json,'$.output.result') IS NOT NULL
                                THEN '$.output.result'
                            WHEN json_type(r.payload_json,'$.output.envelope.result') IS NOT NULL
                                THEN '$.output.envelope.result'
                            ELSE '$.output' END AS output_path,
                        (COALESCE(json_extract(r.payload_json,'$.agent_id'),json_extract(r.payload_json,'$.session_id'))=?1
                            AND json_extract(r.payload_json,'$.id')=r.evidence_id) AS scope_id_valid
                    FROM tool_executions r
                    WHERE r.agent_id=?1 AND r.evidence_id IN ({miss_placeholders})
                )
                SELECT
                    evidence_id,
                    CASE WHEN scope_id_valid THEN {projection} ELSE NULL END
                FROM tool"
            );
            let mut projections = BTreeMap::new();
            {
                let mut stmt = tx.prepare(&miss_sql)?;
                let rows = stmt.query_map(rusqlite::params_from_iter(miss_values), |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
                })?;
                for row in rows {
                    let (id, proj) = row?;
                    projections.insert(id, proj);
                }
            }
            for (id, content_hash, created_at, rev, cache_put) in misses {
                let tool_projection_json = projections.remove(&id).flatten();
                prefetched.insert(
                    Key::new(Family::ToolExecution, id),
                    PrefetchedRecord::Row(PrefetchedRow {
                        fingerprint: Fingerprint {
                            content_hash,
                            sequence: None,
                            turn_index: None,
                            created_at,
                            owner_kind: None,
                            owner_id: None,
                            revision_marker: "canonical_body".to_owned(),
                            payload_bytes: 0,
                            related_turn_id: None,
                            frozen_payload_digest: None,
                        },
                        revision: Some(rev),
                        payload_json: None,
                        tool_projection_json,
                        cache_put,
                    }),
                );
            }
        }
        return Ok(fetched_rows);
    }

    if family == Family::Turn {
        let header_sql = format!(
            "SELECT
                r.turn_id,
                r.turn_index,
                r.created_at,
                r.owner_kind,
                r.owner_id,
                r.terminal_kind,
                r.completed_at,
                r.content_deleted_at,
                CASE WHEN r.identity_incarnation=?2 THEN r.input_evidence_revision ELSE NULL END,
                COALESCE(rev.summary_revision, 0),
                COALESCE(rev.detail_revision, 0),
                COALESCE(rev.result_settled, 0)
             FROM turn_records r
             LEFT JOIN conversation_turn_revisions rev
               ON rev.agent_id = r.agent_id AND rev.turn_id = r.turn_id
             WHERE r.agent_id=?1 AND r.turn_id IN ({row_placeholders})"
        );
        let mut misses: Vec<(
            String,
            Option<u64>,
            String,
            Option<String>,
            Option<String>,
            u64,
            (VersionedEvidenceKey, u64),
        )> = Vec::new();
        {
            let mut stmt = tx.prepare(&header_sql)?;
            let rows = stmt.query_map(rusqlite::params_from_iter(row_values), |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<i64>>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, Option<String>>(4)?,
                    r.get::<_, Option<String>>(5)?,
                    r.get::<_, Option<String>>(6)?,
                    r.get::<_, Option<String>>(7)?,
                    r.get::<_, Option<u64>>(8)?,
                    r.get::<_, i64>(9)?,
                    r.get::<_, i64>(10)?,
                    r.get::<_, i64>(11)?,
                ))
            })?;
            for row in rows {
                let (
                    id,
                    turn_index_raw,
                    created_at,
                    owner_kind,
                    owner_id,
                    terminal_kind,
                    completed_at,
                    content_deleted_at,
                    revision,
                    summary_rev,
                    detail_rev,
                    result_settled,
                ) = row?;
                fetched_rows += 1;
                let Some(rev) = revision else {
                    prefetched.insert(
                        Key::new(Family::Turn, id),
                        PrefetchedRecord::NeedsPreparation,
                    );
                    continue;
                };
                let turn_index = turn_index_raw.map(u64::try_from).transpose()?;
                let cache_key = VersionedEvidenceKey {
                    agent_id: scope.agent_id.clone(),
                    identity_incarnation: scope.identity_incarnation,
                    family: Family::Turn,
                    record_id: id.clone(),
                    version: EvidenceBodyVersion::Turn {
                        input_evidence_revision: rev,
                        summary_revision: u64::try_from(summary_rev.max(0))?,
                        detail_revision: u64::try_from(detail_rev.max(0))?,
                        result_settled: result_settled != 0,
                        turn_index,
                        created_at: created_at.clone(),
                        owner_kind: owner_kind.clone(),
                        owner_id: owner_id.clone(),
                        terminal_kind,
                        completed_at,
                        content_deleted_at,
                    },
                };
                if let Some(entry) = cache.get(&cache_key) {
                    prefetched.insert(
                        Key::new(Family::Turn, id),
                        PrefetchedRecord::CachedHit {
                            entry,
                            related_turn_id: None,
                        },
                    );
                    continue;
                }
                misses.push((
                    id,
                    turn_index,
                    created_at,
                    owner_kind,
                    owner_id,
                    rev,
                    (cache_key, read_gen),
                ));
            }
        }

        for chunk in misses.chunks(INPUT_PREPARE_PAYLOAD_MISS_CHUNK_SIZE) {
            let miss_placeholders = build_placeholders(2, chunk.len());
            let mut miss_values = Vec::with_capacity(chunk.len() + 1);
            miss_values.push(rusqlite::types::Value::Text(scope.agent_id.clone()));
            miss_values.extend(
                chunk
                    .iter()
                    .map(|(id, _, _, _, _, _, _)| rusqlite::types::Value::Text(id.clone())),
            );
            let miss_sql = format!(
                "SELECT r.turn_id, r.payload_json
                 FROM turn_records r
                 WHERE r.agent_id=?1 AND r.turn_id IN ({miss_placeholders})"
            );
            let mut payloads = BTreeMap::new();
            {
                let mut stmt = tx.prepare(&miss_sql)?;
                let rows = stmt.query_map(rusqlite::params_from_iter(miss_values), |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })?;
                for row in rows {
                    let (id, payload) = row?;
                    payloads.insert(id, payload);
                }
            }
            for (id, turn_index, created_at, owner_kind, owner_id, rev, cache_put) in chunk {
                let Some(payload_json) = payloads.remove(id) else {
                    continue;
                };
                let payload_bytes = payload_json.len();
                prefetched.insert(
                    Key::new(Family::Turn, id),
                    PrefetchedRecord::Row(PrefetchedRow {
                        fingerprint: Fingerprint {
                            content_hash: None,
                            sequence: None,
                            turn_index: *turn_index,
                            created_at: created_at.clone(),
                            owner_kind: owner_kind.clone(),
                            owner_id: owner_id.clone(),
                            revision_marker: "canonical_body".to_owned(),
                            payload_bytes,
                            related_turn_id: None,
                            frozen_payload_digest: None,
                        },
                        revision: Some(*rev),
                        payload_json: Some(payload_json),
                        tool_projection_json: None,
                        cache_put: Some(cache_put.clone()),
                    }),
                );
            }
        }
        return Ok(fetched_rows);
    }

    // Remaining cacheable families: Message, Transcript, Brief, Attempt, Outcome.
    let (table, id_col) = table(family);
    let (hash, seq, header_created, revision_marker) = match family {
        Family::Message => ("r.content_hash", "r.message_seq", "r.created_at", "'canonical_body'"),
        Family::Transcript => (
            "r.content_hash",
            "r.transcript_seq",
            "r.created_at",
            "'canonical_body'",
        ),
        Family::Brief => (
            "r.content_hash",
            "NULL",
            "r.created_at",
            "CAST(COALESCE(r.created_event_seq,0) AS TEXT)",
        ),
        Family::Attempt => (
            "NULL",
            "NULL",
            "''",
            "r.lifecycle_state||':'||r.source_generation||':'||COALESCE(r.terminal_outcome_id,'')||':'||COALESCE(r.recovery_of_attempt_id,'')",
        ),
        Family::Outcome => ("NULL", "NULL", "''", "r.attempt_id"),
        Family::Turn | Family::ToolExecution | Family::WorkExecution => {
            unreachable!("handled above")
        }
    };
    let related_turn = match family {
        Family::Transcript => "r.turn_id",
        Family::Message => "(SELECT a.turn_id FROM conversation_input_assignments a WHERE a.agent_id=r.agent_id AND a.message_id=r.evidence_id)",
        _ => "NULL",
    };
    let header_sql = format!(
        "SELECT
            r.{id_col},
            {hash},
            {seq},
            {header_created},
            {revision_marker},
            {related_turn},
            CASE WHEN r.identity_incarnation=?2 THEN r.input_evidence_revision ELSE NULL END
         FROM {table} r
         WHERE r.agent_id=?1 AND r.{id_col} IN ({row_placeholders})"
    );
    struct NonTurnMiss {
        id: String,
        content_hash: Option<String>,
        sequence: Option<u64>,
        created_at: String,
        revision_marker: String,
        related_turn_id: Option<String>,
        revision: u64,
        cache_put: Option<(VersionedEvidenceKey, u64)>,
    }
    let mut misses: Vec<NonTurnMiss> = Vec::new();
    {
        let mut stmt = tx.prepare(&header_sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(row_values), |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, Option<String>>(1)?,
                r.get::<_, Option<i64>>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, Option<String>>(5)?,
                r.get::<_, Option<u64>>(6)?,
            ))
        })?;
        for row in rows {
            let (id, content_hash, seq_raw, created_at, revision_marker, related_turn_id, revision) =
                row?;
            fetched_rows += 1;
            let Some(rev) = revision else {
                prefetched.insert(Key::new(family, id), PrefetchedRecord::NeedsPreparation);
                continue;
            };
            let sequence = seq_raw.map(u64::try_from).transpose()?;
            let version = match family {
                Family::Message => content_hash.as_ref().map(|h| EvidenceBodyVersion::Hashed {
                    input_evidence_revision: rev,
                    content_hash: h.clone(),
                    sequence,
                    created_at: created_at.clone(),
                    transcript_turn_id: None,
                }),
                Family::Transcript => content_hash.as_ref().map(|h| EvidenceBodyVersion::Hashed {
                    input_evidence_revision: rev,
                    content_hash: h.clone(),
                    sequence,
                    created_at: created_at.clone(),
                    transcript_turn_id: related_turn_id.clone(),
                }),
                Family::Brief => content_hash.as_ref().map(|h| EvidenceBodyVersion::Brief {
                    input_evidence_revision: rev,
                    created_event_seq_marker: revision_marker.clone(),
                    content_hash: h.clone(),
                    created_at: created_at.clone(),
                }),
                Family::Attempt => Some(EvidenceBodyVersion::Attempt {
                    input_evidence_revision: rev,
                    revision_marker: revision_marker.clone(),
                }),
                Family::Outcome => Some(EvidenceBodyVersion::Outcome {
                    input_evidence_revision: rev,
                    attempt_id_marker: revision_marker.clone(),
                }),
                _ => None,
            };
            let cache_key = version.map(|version| VersionedEvidenceKey {
                agent_id: scope.agent_id.clone(),
                identity_incarnation: scope.identity_incarnation,
                family,
                record_id: id.clone(),
                version,
            });
            if let Some(ref ck) = cache_key {
                if let Some(entry) = cache.get(ck) {
                    prefetched.insert(
                        Key::new(family, id),
                        PrefetchedRecord::CachedHit {
                            entry,
                            related_turn_id,
                        },
                    );
                    continue;
                }
            }
            misses.push(NonTurnMiss {
                id,
                content_hash,
                sequence,
                created_at,
                revision_marker,
                related_turn_id,
                revision: rev,
                cache_put: cache_key.map(|ck| (ck, read_gen)),
            });
        }
    }

    let miss_created_expr = match family {
        Family::Attempt => "COALESCE(json_extract(r.payload_json,'$.admitted_at'),'')",
        Family::Outcome => "COALESCE(json_extract(r.payload_json,'$.created_at'),'')",
        _ => "''",
    };
    for chunk in misses.chunks(INPUT_PREPARE_PAYLOAD_MISS_CHUNK_SIZE) {
        let miss_placeholders = build_placeholders(2, chunk.len());
        let mut miss_values = Vec::with_capacity(chunk.len() + 1);
        miss_values.push(rusqlite::types::Value::Text(scope.agent_id.clone()));
        miss_values.extend(
            chunk
                .iter()
                .map(|m| rusqlite::types::Value::Text(m.id.clone())),
        );
        let miss_sql = format!(
            "SELECT r.{id_col}, {miss_created_expr}, r.payload_json
             FROM {table} r
             WHERE r.agent_id=?1 AND r.{id_col} IN ({miss_placeholders})"
        );
        let mut payloads = BTreeMap::new();
        {
            let mut stmt = tx.prepare(&miss_sql)?;
            let rows = stmt.query_map(rusqlite::params_from_iter(miss_values), |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })?;
            for row in rows {
                let (id, extracted_created, payload) = row?;
                payloads.insert(id, (extracted_created, payload));
            }
        }
        for miss in chunk {
            let Some((extracted_created, payload_json)) = payloads.remove(&miss.id) else {
                continue;
            };
            let created_at = if matches!(family, Family::Attempt | Family::Outcome) {
                extracted_created
            } else {
                miss.created_at.clone()
            };
            let payload_bytes = payload_json.len();
            prefetched.insert(
                Key::new(family, &miss.id),
                PrefetchedRecord::Row(PrefetchedRow {
                    fingerprint: Fingerprint {
                        content_hash: miss.content_hash.clone(),
                        sequence: miss.sequence,
                        turn_index: None,
                        created_at,
                        owner_kind: None,
                        owner_id: None,
                        revision_marker: miss.revision_marker.clone(),
                        payload_bytes,
                        related_turn_id: miss.related_turn_id.clone(),
                        frozen_payload_digest: None,
                    },
                    revision: Some(miss.revision),
                    payload_json: Some(payload_json),
                    tool_projection_json: None,
                    cache_put: miss.cache_put.clone(),
                }),
            );
        }
    }
    Ok(fetched_rows)
}

fn prefetch_family_batch_uncached_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    family: Family,
    live_ids: &[&str],
    prefetched: &mut BTreeMap<Key, PrefetchedRecord>,
) -> Result<usize> {
    // Single batched canonical read for all non-tombstoned keys in this chunk.
    let row_placeholders = build_placeholders(3, live_ids.len());
    let mut row_values = Vec::with_capacity(live_ids.len() + 2);
    row_values.push(rusqlite::types::Value::Text(scope.agent_id.clone()));
    row_values.push(rusqlite::types::Value::Integer(i64::try_from(
        scope.identity_incarnation,
    )?));
    row_values.extend(
        live_ids
            .iter()
            .map(|id| rusqlite::types::Value::Text((*id).to_owned())),
    );

    let mut fetched_rows = 0usize;
    if family == Family::ToolExecution {
        let projection = tool_projection_json_expr();
        let sql = format!(
            "WITH tool AS (
                SELECT
                    r.evidence_id,
                    r.agent_id,
                    r.work_item_id,
                    r.turn_id,
                    r.content_hash,
                    r.created_at,
                    r.identity_incarnation,
                    r.input_evidence_revision,
                    r.payload_json,
                    CASE
                        WHEN json_type(r.payload_json,'$.output.result') IS NOT NULL
                            THEN '$.output.result'
                        WHEN json_type(r.payload_json,'$.output.envelope.result') IS NOT NULL
                            THEN '$.output.envelope.result'
                        ELSE '$.output' END AS output_path,
                    (COALESCE(json_extract(r.payload_json,'$.agent_id'),json_extract(r.payload_json,'$.session_id'))=?1
                        AND json_extract(r.payload_json,'$.id')=r.evidence_id) AS scope_id_valid
                FROM tool_executions r
                WHERE r.agent_id=?1 AND r.evidence_id IN ({row_placeholders})
            )
            SELECT
                evidence_id,
                content_hash,
                created_at,
                CASE WHEN identity_incarnation=?2 THEN input_evidence_revision ELSE NULL END,
                CASE WHEN scope_id_valid THEN {projection} ELSE NULL END
            FROM tool"
        );
        let mut statement = tx.prepare(&sql)?;
        let rows = statement.query_map(rusqlite::params_from_iter(row_values), |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, Option<String>>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<u64>>(3)?,
                r.get::<_, Option<String>>(4)?,
            ))
        })?;
        for row in rows {
            let (id, content_hash, created_at, revision, tool_projection_json) = row?;
            fetched_rows += 1;
            prefetched.insert(
                Key::new(Family::ToolExecution, id),
                PrefetchedRecord::Row(PrefetchedRow {
                    fingerprint: Fingerprint {
                        content_hash,
                        sequence: None,
                        turn_index: None,
                        created_at,
                        owner_kind: None,
                        owner_id: None,
                        revision_marker: "canonical_body".to_owned(),
                        payload_bytes: 0,
                        related_turn_id: None,
                        frozen_payload_digest: None,
                    },
                    revision,
                    payload_json: None,
                    tool_projection_json,
                    cache_put: None,
                }),
            );
        }
    } else {
        let (table, id_col) = table(family);
        let (hash, seq, index, created, owner_kind, owner_id, revision_marker) = match family {
            Family::Turn => (
                "NULL",
                "NULL",
                "r.turn_index",
                "r.created_at",
                "r.owner_kind",
                "r.owner_id",
                "'canonical_body'",
            ),
            Family::Message => (
                "r.content_hash",
                "r.message_seq",
                "NULL",
                "r.created_at",
                "NULL",
                "NULL",
                "'canonical_body'",
            ),
            Family::Transcript => (
                "r.content_hash",
                "r.transcript_seq",
                "NULL",
                "r.created_at",
                "NULL",
                "NULL",
                "'canonical_body'",
            ),
            Family::Brief => (
                "r.content_hash",
                "NULL",
                "NULL",
                "r.created_at",
                "NULL",
                "NULL",
                "CAST(COALESCE(r.created_event_seq,0) AS TEXT)",
            ),
            Family::Attempt => (
                "NULL",
                "NULL",
                "NULL",
                "COALESCE(json_extract(r.payload_json,'$.admitted_at'),'')",
                "NULL",
                "NULL",
                "r.lifecycle_state||':'||r.source_generation||':'||COALESCE(r.terminal_outcome_id,'')||':'||COALESCE(r.recovery_of_attempt_id,'')",
            ),
            Family::Outcome => (
                "NULL",
                "NULL",
                "NULL",
                "COALESCE(json_extract(r.payload_json,'$.created_at'),'')",
                "NULL",
                "NULL",
                "r.attempt_id",
            ),
            Family::WorkExecution => (
                "NULL",
                "NULL",
                "NULL",
                "''",
                "NULL",
                "NULL",
                "r.source_revision||':'||r.generation||':'||r.lifecycle_state",
            ),
            Family::ToolExecution => unreachable!("ToolExecution handled above"),
        };
        let related_turn = match family {
            Family::Transcript => "r.turn_id",
            Family::Message => "(SELECT a.turn_id FROM conversation_input_assignments a WHERE a.agent_id=r.agent_id AND a.message_id=r.evidence_id)",
            _ => "NULL",
        };
        let sql = format!(
            "SELECT
                r.{id_col},
                {hash},
                {seq},
                {index},
                {created},
                {owner_kind},
                {owner_id},
                {revision_marker},
                {related_turn},
                CASE WHEN r.identity_incarnation=?2 THEN r.input_evidence_revision ELSE NULL END,
                r.payload_json
             FROM {table} r
             WHERE r.agent_id=?1 AND r.{id_col} IN ({row_placeholders})"
        );
        for chunk in live_ids.chunks(INPUT_PREPARE_PAYLOAD_MISS_CHUNK_SIZE) {
            let chunk_placeholders = build_placeholders(3, chunk.len());
            let sql = sql.replacen(&row_placeholders, &chunk_placeholders, 1);
            let mut chunk_values = Vec::with_capacity(chunk.len() + 2);
            chunk_values.push(rusqlite::types::Value::Text(scope.agent_id.clone()));
            chunk_values.push(rusqlite::types::Value::Integer(i64::try_from(
                scope.identity_incarnation,
            )?));
            chunk_values.extend(
                chunk
                    .iter()
                    .map(|id| rusqlite::types::Value::Text((*id).to_owned())),
            );
            let mut statement = tx.prepare(&sql)?;
            let rows = statement.query_map(rusqlite::params_from_iter(chunk_values), |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, Option<i64>>(2)?,
                    r.get::<_, Option<i64>>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, Option<String>>(5)?,
                    r.get::<_, Option<String>>(6)?,
                    r.get::<_, String>(7)?,
                    r.get::<_, Option<String>>(8)?,
                    r.get::<_, Option<u64>>(9)?,
                    r.get::<_, String>(10)?,
                ))
            })?;
            for row in rows {
                let (
                    id,
                    content_hash,
                    sequence,
                    turn_index,
                    created_at,
                    owner_kind,
                    owner_id,
                    revision_marker,
                    related_turn_id,
                    revision,
                    payload_json,
                ) = row?;
                fetched_rows += 1;
                let payload_bytes = payload_json.len();
                prefetched.insert(
                    Key::new(family, id),
                    PrefetchedRecord::Row(PrefetchedRow {
                        fingerprint: Fingerprint {
                            content_hash,
                            sequence: sequence.map(u64::try_from).transpose()?,
                            turn_index: turn_index.map(u64::try_from).transpose()?,
                            created_at,
                            owner_kind,
                            owner_id,
                            revision_marker,
                            payload_bytes,
                            related_turn_id,
                            frozen_payload_digest: None,
                        },
                        revision,
                        payload_json: Some(payload_json),
                        tool_projection_json: None,
                        cache_put: None,
                    }),
                );
            }
        }
    }

    Ok(fetched_rows)
}

fn observe_prefetched_qualification_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    binding: &Binding,
    key: &Key,
    row: PrefetchedRow,
) -> Result<(ObservedInputQualification, PreparedInputEvidence)> {
    let revision = row
        .revision
        .ok_or_else(|| InputEvidenceSnapshotError::needs_preparation(scope, &key.id))?;
    let fingerprint = row.fingerprint;
    if key.family == Family::ToolExecution {
        let actual_digest = normalized_payload_digest(
            fingerprint
                .content_hash
                .as_deref()
                .context("Tool projection needs canonical normalized content hash")?,
        )?;
        let projected = match row.tool_projection_json {
            Some(json) => finalize_tool_projection_tx(tx, &scope.agent_id, &key.id, &json)?,
            None => tool_projection_on(tx, &scope.agent_id, &key.id)?,
        };
        prepare_attribution::count(prepare_attribution::family_stage(Family::ToolExecution), 0);
        prepare_attribution::record_family_load(Family::ToolExecution, 0);
        return Ok((
            ObservedInputQualification {
                fingerprint,
                digest: actual_digest,
                canonical: None,
                attempt_turn_proof: None,
                revision,
            },
            PreparedInputEvidence::ToolExecution(projected),
        ));
    }
    let payload = row
        .payload_json
        .context("prefetched non-tool evidence missing payload_json")?;
    prepare_attribution::count(
        prepare_attribution::family_stage(key.family),
        payload.len() as u64,
    );
    prepare_attribution::record_family_load(key.family, payload.len() as u64);
    let actual_digest = prepare_attribution::hash(payload.as_bytes());
    if validate_canonical_payload_digest(scope, key, &fingerprint, &actual_digest).is_err() {
        observed_projection_drift(&key.id);
    }
    let canonical = decode_canonical_with_marker_on(
        tx,
        &scope.agent_id,
        key,
        &payload,
        &fingerprint.revision_marker,
    )?;
    let attempt_turn_proof = match &canonical {
        CanonicalInputEvidence::Attempt(attempt) => {
            Some(attempt_turn::for_load(tx, scope, binding, attempt)?)
        }
        _ => None,
    };
    let record = prepare_record_on(tx, &scope.agent_id, key, Some(canonical))?;
    Ok((
        ObservedInputQualification {
            fingerprint,
            digest: actual_digest,
            canonical: None,
            attempt_turn_proof,
            revision,
        },
        record,
    ))
}

/// Called after actual retention/removal SQL in that same transaction. No
/// ignored delete is reported as a removal, and old RAM pins cannot repersist it.
/// Publish what retention actually deleted, using the tombstone committed in
/// the same transaction. The digest stays in the resident handoff only.
pub(super) fn publish_pruned_input_evidence_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    removals: Vec<CommittedEvidenceRemoval>,
) -> Result<CommittedInputEvidenceDelta> {
    require_current_scope(tx, scope)?;
    let binding = binding_on(tx, scope)?;
    let mut keys = Vec::with_capacity(removals.len());
    let mut output_recall_invalidation = None;
    for removal in &removals {
        ensure!(
            &removal.scope == scope
                && canonical_input::prune_revision_on(tx, scope, &removal.key)?
                    == Some(removal.revision)
                && canonical_input::revision_on(tx, scope, &removal.key)?.is_none(),
            "retention handoff must match the scoped canonical tombstone"
        );
        if let Some(invalidation) =
            task_output::register_pruned_focused_input_tx(tx, scope, &removal.key)?
        {
            output_recall_invalidation = Some(invalidation);
        }
        keys.push(removal.key.clone());
    }
    if !removals.is_empty() {
        bump_input_evidence_mutation_tx(tx, &scope.agent_id, u64::try_from(removals.len())?)?;
    }
    Ok(CommittedInputEvidenceDelta {
        output_recall_invalidation,
        execution: execution::prune_tx(tx, scope, &binding, &keys)?,
        removals,
        ..Default::default()
    })
}

#[cfg(test)]
pub(crate) fn prune_input_evidence_for_test_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    keys: &[Key],
) -> Result<CommittedInputEvidenceDelta> {
    require_current_scope(tx, scope)?;
    let mut removals = Vec::new();
    for key in keys {
        let revision = canonical_input::revision_on(tx, scope, key)?
            .context("test expects an owned InputEvidence row")?
            .checked_add(1)
            .context("prune revision overflow")?;
        let (table, id) = table(key.family);
        let related_turn_id: Option<String> = if key.family == Family::Transcript {
            tx.query_row(
                "SELECT turn_id FROM transcript_entries
                 WHERE agent_id=?1 AND identity_incarnation=?2 AND evidence_id=?3",
                params![scope.agent_id, scope.identity_incarnation, key.id],
                |row| row.get(0),
            )?
        } else {
            None
        };
        // The canonical Message tombstone captures its order and Task
        // association while the Message still exists in this transaction.
        tx.execute(
            "INSERT INTO input_evidence_prune_tombstones
                (agent_id,identity_incarnation,family,record_id,prune_revision,related_turn_id)
             VALUES(?1,?2,?3,?4,?5,?6)",
            params![
                scope.agent_id,
                scope.identity_incarnation,
                key.family.as_str(),
                key.id,
                revision,
                related_turn_id
            ],
        )?;
        let payload: String = tx.query_row(
            &format!("DELETE FROM {table} WHERE agent_id=?1 AND identity_incarnation=?2 AND {id}=?3 RETURNING payload_json"),
            params![scope.agent_id, scope.identity_incarnation, key.id],
            |row| row.get(0),
        )?;
        removals.push(CommittedEvidenceRemoval {
            scope: scope.clone(),
            key: key.clone(),
            revision,
            previous_content_digest: Some(bytes_digest(payload.as_bytes())),
        });
    }
    publish_pruned_input_evidence_tx(tx, scope, removals)
}

/// Validated `(agent_id, identity_incarnation)` continuity binding token for
/// single-layer scoped evidence readers (`CachedScopedEvidenceReader`).
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Debug, Clone)]
pub(in crate::runtime_db) struct ScopedContinuityBinding(Binding);

#[cfg_attr(not(test), allow(dead_code))]
pub(in crate::runtime_db) fn load_scoped_continuity_binding_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
) -> Result<ScopedContinuityBinding> {
    binding_on(tx, scope).map(ScopedContinuityBinding)
}

/// Outcome of loading one `(scope, family, record_id)` through the two-step
/// tombstone + header/version probe + `VersionedEvidenceCache` pipeline.
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Debug, Clone)]
pub(in crate::runtime_db) enum ScopedRecordLoadOutcome {
    Qualified {
        evidence: Arc<QualifiedInputEvidence>,
        /// Live `conversation_input_assignments.turn_id` observed on `tx` for
        /// `Message` rows (not yet filtered for Turn body presence in `scope`).
        live_message_turn_id: Option<String>,
    },
    /// Physically pruned in `scope` with a canonical `input_evidence_prune_tombstones` row.
    Tombstoned,
    /// No row exists for `(agent_id, record_id)` and no prune tombstone exists in `scope`.
    Missing,
    /// A row exists for `(agent_id, record_id)`, but belongs to another
    /// `identity_incarnation` or has `input_evidence_revision IS NULL`.
    UnqualifiedScopeOrNullRevision,
}

#[cfg_attr(not(test), allow(dead_code))]
pub(in crate::runtime_db) fn select_scoped_window_keys_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    binding: &ScopedContinuityBinding,
    selector: &InputWindowSelector,
    limit: usize,
) -> Result<Vec<Key>> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    qualified_window_keys(tx, scope, &binding.0, selector, limit)
}

#[cfg_attr(not(test), allow(dead_code))]
pub(in crate::runtime_db) fn select_scoped_live_protocol_keys_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    binding: &ScopedContinuityBinding,
) -> Result<Vec<Key>> {
    qualified_live_protocol_keys(tx, scope, &binding.0, MAX_RECORDS)
}

/// Batched `turn_id IN (...)` transcript key selector scoped to
/// `(agent_id, identity_incarnation)` and excluding `input_evidence_prune_tombstones`.
/// Preserves empty turns by initializing an empty `BTreeSet` for every requested `turn_id`.
#[cfg_attr(not(test), allow(dead_code))]
pub(in crate::runtime_db) fn select_scoped_turn_transcript_keys_batch_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    turn_ids: &[String],
) -> Result<BTreeMap<String, BTreeSet<Key>>> {
    let mut by_turn = BTreeMap::new();
    let mut unique_turns = Vec::new();
    for turn_id in turn_ids {
        if !by_turn.contains_key(turn_id) {
            by_turn.insert(turn_id.clone(), BTreeSet::new());
            unique_turns.push(turn_id.clone());
        }
    }
    for chunk in unique_turns.chunks(INPUT_PREPARE_PREFETCH_BATCH_SIZE) {
        let placeholders = build_placeholders(3, chunk.len());
        let sql = format!(
            "SELECT e.turn_id, e.evidence_id
             FROM transcript_entries e
             WHERE e.agent_id=?1 AND e.identity_incarnation=?2
               AND e.turn_id IN ({placeholders})
               AND NOT EXISTS(
                   SELECT 1 FROM input_evidence_prune_tombstones t
                   WHERE t.agent_id=e.agent_id
                     AND t.identity_incarnation=e.identity_incarnation
                     AND t.family='transcript'
                     AND t.record_id=e.evidence_id
               )
             ORDER BY e.turn_id, e.evidence_id"
        );
        let mut values = Vec::with_capacity(chunk.len() + 2);
        values.push(rusqlite::types::Value::Text(scope.agent_id.clone()));
        values.push(rusqlite::types::Value::Integer(i64::try_from(
            scope.identity_incarnation,
        )?));
        values.extend(chunk.iter().cloned().map(rusqlite::types::Value::Text));
        let mut stmt = tx.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(values), |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?;
        for row in rows {
            let (turn_id, evidence_id) = row?;
            if let Some(keys) = by_turn.get_mut(&turn_id) {
                keys.insert(Key::new(Family::Transcript, evidence_id));
            }
        }
    }
    Ok(by_turn)
}

/// Batched check returning the subset of `turn_ids` that are live, owned by
/// `scope` (`identity_incarnation` + non-null `input_evidence_revision`), and
/// not tombstoned in `input_evidence_prune_tombstones`.
#[cfg_attr(not(test), allow(dead_code))]
pub(in crate::runtime_db) fn filter_present_scoped_turns_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    turn_ids: &BTreeSet<String>,
) -> Result<BTreeSet<String>> {
    if turn_ids.is_empty() {
        return Ok(BTreeSet::new());
    }
    let all_ids: Vec<&str> = turn_ids.iter().map(String::as_str).collect();
    let mut present = BTreeSet::new();
    for chunk in all_ids.chunks(INPUT_PREPARE_PREFETCH_BATCH_SIZE) {
        let placeholders = build_placeholders(3, chunk.len());
        let sql = format!(
            "SELECT r.turn_id
             FROM turn_records r
             WHERE r.agent_id=?1
               AND r.identity_incarnation=?2
               AND r.input_evidence_revision IS NOT NULL
               AND r.turn_id IN ({placeholders})
               AND NOT EXISTS(
                   SELECT 1 FROM input_evidence_prune_tombstones t
                   WHERE t.agent_id=r.agent_id
                     AND t.identity_incarnation=r.identity_incarnation
                     AND t.family='turn'
                     AND t.record_id=r.turn_id
               )"
        );
        let mut values = Vec::with_capacity(chunk.len() + 2);
        values.push(rusqlite::types::Value::Text(scope.agent_id.clone()));
        values.push(rusqlite::types::Value::Integer(i64::try_from(
            scope.identity_incarnation,
        )?));
        values.extend(
            chunk
                .iter()
                .map(|id| rusqlite::types::Value::Text((*id).to_owned())),
        );
        let mut stmt = tx.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(values), |r| {
            r.get::<_, String>(0)
        })?;
        for row in rows {
            present.insert(row?);
        }
    }
    Ok(present)
}

/// Batch-load and qualify `ids` for `family` in `scope` on `tx`, consulting and
/// populating `VersionedEvidenceCache` when `active_cache` is present
/// (`PRAGMA query_only = ON` with pre-`BEGIN` `read_gen`).
#[cfg_attr(not(test), allow(dead_code))]
pub(in crate::runtime_db) fn load_scoped_family_records_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    binding: &ScopedContinuityBinding,
    family: Family,
    ids: &[String],
    active_cache: Option<&super::evidence_cache::ActiveEvidenceCacheContext>,
) -> Result<BTreeMap<String, ScopedRecordLoadOutcome>> {
    if ids.is_empty() {
        return Ok(BTreeMap::new());
    }
    let mut unique_ids = Vec::with_capacity(ids.len());
    let mut seen = BTreeSet::new();
    for id in ids {
        if seen.insert(id.as_str()) {
            unique_ids.push(id.clone());
        }
    }
    let mut outcomes = BTreeMap::new();
    for chunk in unique_ids.chunks(INPUT_PREPARE_PREFETCH_BATCH_SIZE) {
        let mut prefetched = BTreeMap::new();
        prefetch_family_batch_tx(tx, scope, family, chunk, active_cache, &mut prefetched)?;
        for id in chunk {
            let key = Key::new(family, id);
            let record = prefetched
                .remove(&key)
                .context("prefetched input evidence entry missing")?;
            let outcome = match record {
                PrefetchedRecord::Tombstoned => {
                    ensure!(
                        canonical_input::revision_on(tx, scope, &key)?.is_none(),
                        "pruned evidence reappeared without committed writer"
                    );
                    ScopedRecordLoadOutcome::Tombstoned
                }
                PrefetchedRecord::Missing => ScopedRecordLoadOutcome::Missing,
                PrefetchedRecord::NeedsPreparation => {
                    ScopedRecordLoadOutcome::UnqualifiedScopeOrNullRevision
                }
                PrefetchedRecord::CachedHit {
                    entry,
                    related_turn_id,
                } => {
                    prepare_attribution::count(
                        &crate::diagnostics::attribution::INPUT_PREPARE_CACHE_HIT,
                        1,
                    );
                    prepare_attribution::count(
                        prepare_attribution::family_stage(family),
                        entry.payload_bytes as u64,
                    );
                    prepare_attribution::record_family_load(family, entry.payload_bytes as u64);
                    let qualified = match &entry.qualified.record {
                        PreparedInputEvidence::Attempt(attempt) => {
                            let proof = attempt_turn::for_load(tx, scope, &binding.0, attempt)?;
                            if entry.qualified.attempt_turn_keys.as_ref() == Some(&proof.turn_keys)
                            {
                                entry.qualified
                            } else {
                                let mut updated = (*entry.qualified).clone();
                                let attempt_keys_bytes = json_encoded_len(&proof.turn_keys)?;
                                updated.resident_bytes = entry
                                    .payload_bytes
                                    .saturating_add(16)
                                    .saturating_add(attempt_keys_bytes);
                                updated.attempt_turn_keys = Some(proof.turn_keys);
                                Arc::new(updated)
                            }
                        }
                        _ => entry.qualified,
                    };
                    ScopedRecordLoadOutcome::Qualified {
                        evidence: qualified,
                        live_message_turn_id: related_turn_id,
                    }
                }
                PrefetchedRecord::Row(mut row) => {
                    if active_cache.is_some() {
                        prepare_attribution::count(
                            &crate::diagnostics::attribution::INPUT_PREPARE_CACHE_MISS,
                            1,
                        );
                    }
                    let cache_put = row.cache_put.take();
                    let raw_payload_bytes = if family == Family::ToolExecution {
                        0
                    } else {
                        row.fingerprint.payload_bytes
                    };
                    let (observed, decoded) =
                        observe_prefetched_qualification_tx(tx, scope, &binding.0, &key, row)?;
                    let live_message_turn_id = observed.fingerprint.related_turn_id.clone();
                    let qualified = Arc::new(qualified(
                        scope,
                        key.clone(),
                        observed.revision,
                        observed.digest,
                        observed.fingerprint,
                        decoded,
                        observed.attempt_turn_proof,
                    )?);
                    if let (Some(ctx), Some((cache_key, read_gen))) = (active_cache, cache_put) {
                        ctx.cache.put_if_uninvalidated(
                            cache_key,
                            super::evidence_cache::CachedEvidenceEntry {
                                qualified: Arc::clone(&qualified),
                                payload_bytes: raw_payload_bytes,
                            },
                            read_gen,
                        );
                    }
                    ScopedRecordLoadOutcome::Qualified {
                        evidence: qualified,
                        live_message_turn_id,
                    }
                }
            };
            outcomes.insert(id.clone(), outcome);
        }
    }
    Ok(outcomes)
}

#[cfg(holon_lib_test_shard = "b")]
#[cfg(test)]
#[path = "input_evidence_snapshot_tests.rs"]
mod tests;

#[cfg(test)]
pub(crate) fn prepare_complete_query_for_fixture(
    db: &super::RuntimeDb,
    scope: &InputEvidenceScope,
    ledger: &crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger,
) -> Result<(ResidentInputEvidence, InputEvidenceLoadRequest)> {
    let request = InputEvidenceLoadRequest {
        query: Some(crate::runtime::resident_input_evidence::InputQueryRead {
            selection: crate::runtime::resident_input_evidence::InputQuerySelection {
                required_keys: Default::default(),
                birth_after: Some(0),
            },
            ledger: ledger.clone(),
        }),
        windows: Vec::new(),
        mandatory_roots: Default::default(),
        interrupted_sources: Default::default(),
        selected_completion_brief_ids: Default::default(),
        record_limit: 65_536,
        byte_limit: 64 * 1024 * 1024,
    };
    let InputEvidenceBootstrapSnapshot::Current(snapshot) =
        db.transaction(|tx| prepare_input_evidence_snapshot_tx(tx, scope, &request))?
    else {
        anyhow::bail!("fixture requires a current Input scope");
    };
    Ok((snapshot.resident.with_budget(ledger.clone())?, request))
}
