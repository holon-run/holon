//! Atomic post-dispatch memory transitions and their immutable command results.

use std::{collections::BTreeSet, fmt};

use anyhow::{anyhow, bail, ensure, Context, Result};
use chrono::{DateTime, Utc};
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use sha2::{Digest, Sha256};

use crate::{
    memory::refs::RuntimeRef,
    runtime_db::{
        evidence::{
            append_audit_event_tx, insert_runtime_index_changes_at_tx, upsert_agent_state_at_tx,
        },
        transitions::{AgentStateMutation, PostCommitEffects, TransitionCommit},
        RuntimeDb, RuntimeIndexChange, RuntimeIndexOperation, RuntimeStateTransitionConflict,
    },
    types::{
        AgentIdentityRecord, AgentRegistryStatus, AgentState, ContextEpisodeRecord, TurnRecord,
    },
};

use holon_domain::episode_memory::{
    EpisodeMemoryAuditBinding, EpisodeMemoryIndexBinding, EpisodeMemoryPlan,
};
use holon_storage::episode_continuity as episode_storage;

pub(crate) use holon_domain::episode_memory::EpisodeMemoryReceipt;
pub(crate) use holon_storage::episode_continuity::EPISODE_MEMORY_PHASE;

pub(crate) use holon_domain::{EpisodeMemoryInvocation, EpisodeMemoryKey};

#[derive(Debug, Clone)]
pub(crate) struct EpisodeMemoryTransitionCommand {
    key: EpisodeMemoryKey,
    invocation: EpisodeMemoryInvocation,
    expected_state: Box<AgentState>,
    plan: EpisodeMemoryPlan,
    committed_at: DateTime<Utc>,
    command_digest: String,
    #[cfg(test)]
    fault: Option<EpisodeMemoryFaultPoint>,
}

impl EpisodeMemoryTransitionCommand {
    pub(crate) fn new(
        key: EpisodeMemoryKey,
        invocation: EpisodeMemoryInvocation,
        expected_state: AgentState,
        mut plan: EpisodeMemoryPlan,
        committed_at: DateTime<Utc>,
    ) -> Result<Self> {
        validate_key(&key, &invocation)?;
        plan.outcome.business_fields_changed = expected_state != plan.candidate;
        let digest_input = serde_json::json!({
            "phase": EPISODE_MEMORY_PHASE,
            "key": key,
            "invocation": invocation,
            "expected_state": expected_state,
            "candidate_state": plan.candidate,
            "episode": plan.finalized_episode,
            "audit_events": plan.audit_events,
            "outcome": plan.outcome,
            "committed_at": committed_at,
        });
        let command_digest = format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&canonical_json(digest_input))?)
        );
        Ok(Self {
            key,
            invocation,
            expected_state: Box::new(expected_state),
            plan,
            committed_at,
            command_digest,
            #[cfg(test)]
            fault: None,
        })
    }

    pub(crate) fn key(&self) -> &EpisodeMemoryKey {
        &self.key
    }
    pub(crate) fn invocation(&self) -> &EpisodeMemoryInvocation {
        &self.invocation
    }
    pub(crate) fn command_digest(&self) -> &str {
        &self.command_digest
    }
    #[cfg(test)]
    pub(crate) fn candidate(&self) -> &AgentState {
        &self.plan.candidate
    }

    #[cfg(test)]
    pub(crate) fn with_fault(mut self, fault: EpisodeMemoryFaultPoint) -> Self {
        self.fault = Some(fault);
        self
    }
}

#[derive(Debug, Clone)]
pub(crate) enum EpisodeMemoryCommit {
    Applied {
        receipt: EpisodeMemoryReceipt,
        transition: TransitionCommit,
        episode: Option<ContextEpisodeRecord>,
    },
    Replayed {
        receipt: EpisodeMemoryReceipt,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum EpisodeMemoryError {
    CommandConflict,
    InvocationConflict,
    EmbeddedPhaseCollision,
    LegacyEpisodeCollision { episode_id: String },
    ImmutableEpisodeConflict { episode_id: String },
}

impl fmt::Display for EpisodeMemoryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CommandConflict => {
                f.write_str("episode memory command identity has a different payload")
            }
            Self::InvocationConflict => {
                f.write_str("episode memory invocation binding does not match")
            }
            Self::EmbeddedPhaseCollision => {
                f.write_str("episode memory phase exists without the enclosing command receipt")
            }
            Self::LegacyEpisodeCollision { episode_id } => write!(
                f,
                "legacy episode collision without a complete command receipt: {episode_id}"
            ),
            Self::ImmutableEpisodeConflict { episode_id } => {
                write!(f, "immutable episode content conflict: {episode_id}")
            }
        }
    }
}
impl std::error::Error for EpisodeMemoryError {}

#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EpisodeMemoryFaultPoint {
    AfterValidation,
    AfterEpisodeWrite,
    AfterStateWrite,
    AfterAuditWrites,
    AfterIndexWrites,
    AfterReceiptWrite,
    AfterCommitBeforeAck,
}

impl RuntimeDb {
    pub(crate) fn commit_episode_memory(
        &self,
        command: &EpisodeMemoryTransitionCommand,
    ) -> Result<EpisodeMemoryCommit> {
        let committed = self.transaction(|tx| commit_episode_memory_tx(tx, command))?;
        #[cfg(test)]
        if command.fault == Some(EpisodeMemoryFaultPoint::AfterCommitBeforeAck)
            && matches!(&committed, EpisodeMemoryCommit::Applied { .. })
        {
            return Err(super::persistence::mark_persistence_failure(
                anyhow!("injected episode memory lost commit acknowledgement"),
                super::PersistenceCertainty::Indeterminate,
                super::PersistenceFailurePhase::Commit,
                None,
            ));
        }
        Ok(committed)
    }

    /// `None` digest is reserved for a trusted original dispatch/outcome query;
    /// invocation and durable incarnation are still mandatory and exact.
    pub(crate) fn episode_memory_receipt(
        &self,
        key: &EpisodeMemoryKey,
        command_digest: Option<&str>,
        invocation: &EpisodeMemoryInvocation,
    ) -> Result<Option<EpisodeMemoryReceipt>> {
        validate_key(key, invocation)?;
        load_receipt(&self.connection()?, key, command_digest, invocation)
    }
}

/// Apply the original Episode command within the caller's existing transaction.
/// This does not commit, publish effects, or own the outer commit acknowledgement.
/// Historical replay and the original lifecycle/State OCC checks remain exact.
pub(crate) fn commit_episode_memory_tx(
    tx: &Transaction<'_>,
    command: &EpisodeMemoryTransitionCommand,
) -> Result<EpisodeMemoryCommit> {
    // Replay precedes business OCC and lifecycle validation. The entrypoint
    // must authenticate and authorize the requested historical scope.
    if let Some(receipt) = load_receipt(
        tx,
        &command.key,
        Some(&command.command_digest),
        &command.invocation,
    )? {
        return Ok(EpisodeMemoryCommit::Replayed { receipt });
    }
    validate_new_command(tx, command)?;
    #[cfg(test)]
    inject_fault(command, EpisodeMemoryFaultPoint::AfterValidation)?;

    write_validated_episode_memory_tx(
        tx,
        command,
        &command.plan.candidate,
        command.plan.outcome.business_fields_changed,
        None,
    )
}

// Only this module can mint the token. It borrows the original transaction and
// is consumed once; possession does not prove the enclosing transaction commits.
pub(crate) struct ValidatedEpisodeMemory<'tx, 'connection> {
    tx: &'tx Transaction<'connection>,
    key: &'tx EpisodeMemoryKey,
    invocation: &'tx EpisodeMemoryInvocation,
    expected_state: &'tx AgentState,
    existing_dispatch: bool,
}

/// Call only after the enclosing command's receipt lookup reports absence.
/// A pre-existing phase cannot acknowledge or skip the enclosing business work.
#[cfg(test)]
pub(crate) fn prepare_embedded_episode_memory_tx<'tx, 'connection>(
    tx: &'tx Transaction<'connection>,
    key: &'tx EpisodeMemoryKey,
    invocation: &'tx EpisodeMemoryInvocation,
    expected_state: &'tx AgentState,
) -> Result<ValidatedEpisodeMemory<'tx, 'connection>> {
    validate_key(key, invocation)?;
    if load_receipt(tx, key, None, invocation)?.is_some() {
        return Err(EpisodeMemoryError::EmbeddedPhaseCollision.into());
    }
    validate_identity_tx(tx, key)?;
    ensure!(
        expected_state.id == key.agent_id,
        "episode memory state identity mismatch"
    );
    validate_expected_state_tx(tx, key, expected_state)?;
    ensure!(
        expected_state.turn_index == invocation.turn_index,
        "episode memory dispatch turn index mismatch"
    );
    validate_dispatch_tx(tx, key, invocation)?;
    validate_unfinalized_builder_tx(tx, expected_state)?;
    Ok(ValidatedEpisodeMemory {
        tx,
        key,
        invocation,
        expected_state,
        existing_dispatch: false,
    })
}

/// The original enclosing command validates its State OCC once. This token
/// can only borrow the pre-business State captured by the dispatch proof in
/// this same transaction; ordinary D1 callers retain their Active-only OCC.
pub(crate) fn prepare_existing_dispatch_episode_memory_tx<'tx, 'connection>(
    proof: &'tx super::dispatch_memory::ValidatedDispatchMemoryFinish<'_, 'connection>,
) -> Result<ValidatedEpisodeMemory<'tx, 'connection>> {
    let (tx, key, invocation, expected_state) = proof.embedded_inputs();
    validate_key(key, invocation)?;
    if load_receipt(tx, key, None, invocation)?.is_some() {
        return Err(EpisodeMemoryError::EmbeddedPhaseCollision.into());
    }
    super::dispatch_memory::validate_existing_dispatch_identity_tx(tx, key)?;
    ensure!(
        expected_state.id == key.agent_id && expected_state.turn_index == invocation.turn_index,
        "existing dispatch memory pre-state differs"
    );
    validate_dispatch_tx(tx, key, invocation)?;
    validate_unfinalized_builder_tx(tx, expected_state)?;
    Ok(ValidatedEpisodeMemory {
        tx,
        key,
        invocation,
        expected_state,
        existing_dispatch: true,
    })
}

/// Finish after business writes and the final count/State epilogue. The caller
/// must not write State again after this receipt captures its control revision.
pub(crate) fn write_embedded_episode_memory_tx(
    validated: ValidatedEpisodeMemory<'_, '_>,
    command: &EpisodeMemoryTransitionCommand,
    final_business_state: &AgentState,
    material: Option<&super::dispatch_memory::AdmittedFinalWork<'_, '_>>,
) -> Result<EpisodeMemoryCommit> {
    ensure!(
        command.key == *validated.key
            && command.invocation == *validated.invocation
            && command.expected_state.as_ref() == validated.expected_state,
        "embedded episode command differs from its validated pre-state"
    );
    let actual = state_tx(validated.tx, &validated.key.agent_id)?
        .context("embedded episode final business State is missing")?;
    ensure!(
        actual == *final_business_state,
        "embedded episode final business State was not read back exactly"
    );
    ensure!(
        actual.working_memory == validated.expected_state.working_memory,
        "embedded episode business writes changed the memory baseline"
    );
    ensure!(
        actual.turn_index == validated.invocation.turn_index,
        "embedded episode business State advanced another dispatch"
    );

    // Compare every non-memory field, including future AgentState additions.
    // No stale focus/control/count/workspace field may be copied from the plan.
    let mut planned_business = command.plan.candidate.clone();
    planned_business.working_memory = actual.working_memory.clone();
    ensure!(
        planned_business == actual,
        "embedded episode plan changed a non-memory business field"
    );
    let mut candidate = actual.clone();
    candidate.working_memory = command.plan.candidate.working_memory.clone();
    // Business work may touch the actual Turn; recheck its final ownership and
    // the original identity without rerunning the old State OCC.
    if validated.existing_dispatch {
        super::dispatch_memory::validate_existing_dispatch_identity_tx(
            validated.tx,
            validated.key,
        )?;
    } else {
        validate_identity_tx(validated.tx, validated.key)?;
    }
    validate_dispatch_tx(validated.tx, validated.key, validated.invocation)?;
    validate_memory_plan_tx(validated.tx, command)?;
    #[cfg(test)]
    inject_fault(command, EpisodeMemoryFaultPoint::AfterValidation)?;
    let persist_state = candidate != actual;
    write_validated_episode_memory_tx(validated.tx, command, &candidate, persist_state, material)
}

fn write_validated_episode_memory_tx(
    tx: &Transaction<'_>,
    command: &EpisodeMemoryTransitionCommand,
    candidate: &AgentState,
    persist_state: bool,
    _material: Option<&super::dispatch_memory::AdmittedFinalWork<'_, '_>>,
) -> Result<EpisodeMemoryCommit> {
    if let Some(episode) = command.plan.finalized_episode.as_ref() {
        insert_immutable_episode(tx, episode)?;
    }
    #[cfg(test)]
    inject_fault(command, EpisodeMemoryFaultPoint::AfterEpisodeWrite)?;

    if persist_state {
        upsert_agent_state_at_tx(tx, candidate, command.committed_at)?;
        let stored =
            state_tx(tx, &command.key.agent_id)?.context("episode memory State disappeared")?;
        ensure!(
            stored == *candidate,
            "episode memory candidate was not persisted exactly"
        );
    }
    #[cfg(test)]
    inject_fault(command, EpisodeMemoryFaultPoint::AfterStateWrite)?;

    let scope = crate::runtime::resident_input_evidence::InputEvidenceScope {
        agent_id: command.key.agent_id.clone(),
        identity_incarnation: command.key.identity_incarnation,
    };
    let mut audit_events = Vec::new();
    let mut audit_bindings = Vec::new();
    for event in &command.plan.audit_events {
        let (event, inserted) = append_audit_event_tx(tx, Some(&command.key.agent_id), event)?;
        audit_bindings.push(EpisodeMemoryAuditBinding {
            audit_event_id: event.id.clone(),
            event_seq: event.event_seq,
            event_log_epoch: event.event_log_epoch.clone(),
        });
        if inserted {
            audit_events.push(super::transitions::AuditEventAck::new(event)?);
        }
    }
    #[cfg(test)]
    inject_fault(command, EpisodeMemoryFaultPoint::AfterAuditWrites)?;

    let mut index_bindings = Vec::new();
    if let Some(episode) = command.plan.finalized_episode.as_ref() {
        let change = RuntimeIndexChange {
            agent_id: episode.agent_id.clone(),
            source_kind: "context_episode".into(),
            source_id: episode.id.clone(),
            source_ref: format!("episode:{}", episode.id),
            operation: RuntimeIndexOperation::Upsert,
            source_updated_at: Some(episode.finalized_at),
            reason: "context_episode_written".into(),
        };
        insert_runtime_index_changes_at_tx(tx, &[change.clone()], command.committed_at)?;
        let change_seq = tx.query_row(
            "SELECT produced_change_seq FROM runtime_index_outbox_watermarks WHERE agent_id = ?1",
            [&command.key.agent_id],
            |row| row.get::<_, i64>(0),
        )?;
        index_bindings.push(EpisodeMemoryIndexBinding {
            change_seq,
            source_ref: change.source_ref,
        });
    }
    #[cfg(test)]
    inject_fault(command, EpisodeMemoryFaultPoint::AfterIndexWrites)?;

    let control_revision: i64 = tx.query_row(
        "SELECT control_revision FROM agent_states WHERE agent_id = ?1",
        [&command.key.agent_id],
        |row| row.get(0),
    )?;
    let receipt = EpisodeMemoryReceipt {
        phase: EPISODE_MEMORY_PHASE.into(),
        key: command.key.clone(),
        invocation: command.invocation.clone(),
        command_digest: command.command_digest.clone(),
        outcome: command.plan.outcome.clone(),
        agent_control_revision: u64::try_from(control_revision)
            .context("invalid agent control revision")?,
        audit_bindings,
        index_bindings,
        committed_at: command.committed_at,
    };
    episode_storage::insert_episode_memory_result_tx(tx, &receipt)?;
    #[cfg(test)]
    inject_fault(command, EpisodeMemoryFaultPoint::AfterReceiptWrite)?;

    Ok(EpisodeMemoryCommit::Applied {
        receipt,
        // Even a business no-op has committed a new durable receipt.
        transition: TransitionCommit {
            applied: true,
            effects: Box::new(PostCommitEffects {
                agent_state: Some(AgentStateMutation {
                    expected: Some(command.expected_state.clone()),
                    record: Box::new(candidate.clone()),
                }),
                audit_events,
                scheduler_events: Some(super::current_query::CommittedSchedulerEventFacts {
                    scope,
                    facts: super::current_query::SchedulerEventFacts::read(
                        tx,
                        &command.key.agent_id,
                    )?,
                }),
                notify_memory_index: command.plan.finalized_episode.is_some(),
                ..Default::default()
            }),
            ..Default::default()
        },
        episode: command.plan.finalized_episode.clone(),
    })
}

fn validate_key(key: &EpisodeMemoryKey, invocation: &EpisodeMemoryInvocation) -> Result<()> {
    ensure!(
        !key.agent_id.trim().is_empty() && !key.actual_dispatch_turn_id.trim().is_empty(),
        "episode memory key is empty"
    );
    ensure!(
        key.identity_incarnation > 0,
        "episode memory requires a durable identity incarnation"
    );
    ensure!(
        !invocation.message_id.trim().is_empty() && invocation.turn_index > 0,
        "episode memory invocation is empty"
    );
    Ok(())
}

pub(super) fn load_receipt(
    connection: &Connection,
    key: &EpisodeMemoryKey,
    command_digest: Option<&str>,
    invocation: &EpisodeMemoryInvocation,
) -> Result<Option<EpisodeMemoryReceipt>> {
    let Some(row) = episode_storage::load_episode_memory_result_on(connection, key)? else {
        return Ok(None);
    };
    if command_digest.is_some_and(|digest| digest != row.command_digest) {
        return Err(EpisodeMemoryError::CommandConflict.into());
    }
    if serde_json::from_str::<EpisodeMemoryInvocation>(&row.invocation_json)? != *invocation {
        return Err(EpisodeMemoryError::InvocationConflict.into());
    }
    let receipt: EpisodeMemoryReceipt = serde_json::from_str(&row.result_json)?;
    ensure!(
        receipt.key == *key
            && receipt.phase == EPISODE_MEMORY_PHASE
            && receipt.command_digest == row.command_digest
            && receipt.invocation == *invocation
            && receipt.outcome.finalized_episode_id == row.finalized_episode_id
            && receipt.committed_at.to_rfc3339() == row.committed_at,
        "episode memory receipt columns and payload disagree"
    );
    Ok(Some(receipt))
}

fn validate_new_command(
    tx: &Transaction<'_>,
    command: &EpisodeMemoryTransitionCommand,
) -> Result<()> {
    let key = &command.key;
    validate_identity_tx(tx, key)?;
    ensure!(
        command.expected_state.id == key.agent_id && command.plan.candidate.id == key.agent_id,
        "episode memory state identity mismatch"
    );
    validate_expected_state_tx(tx, key, command.expected_state.as_ref())?;
    ensure!(
        command.plan.candidate.turn_index == command.invocation.turn_index
            && command.expected_state.turn_index == command.invocation.turn_index,
        "episode memory dispatch turn index mismatch"
    );
    validate_dispatch_tx(tx, key, &command.invocation)?;
    validate_unfinalized_builder_tx(tx, command.expected_state.as_ref())?;
    validate_memory_plan_tx(tx, command)
}

fn validate_identity_tx(tx: &Transaction<'_>, key: &EpisodeMemoryKey) -> Result<()> {
    let identity = tx
        .query_row(
            "SELECT payload_json FROM agent_identities WHERE agent_id = ?1",
            [&key.agent_id],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .map(|payload| serde_json::from_str::<AgentIdentityRecord>(&payload))
        .transpose()?;
    ensure!(
        identity
            .as_ref()
            .is_some_and(|identity| identity.agent_id == key.agent_id
                && identity.incarnation == key.identity_incarnation
                && identity.status == AgentRegistryStatus::Active),
        "episode memory durable identity incarnation is no longer active"
    );
    Ok(())
}

fn state_tx(tx: &Transaction<'_>, agent_id: &str) -> Result<Option<AgentState>> {
    super::repositories::projected_agent_state_on(tx, agent_id)
}

fn validate_expected_state_tx(
    tx: &Transaction<'_>,
    key: &EpisodeMemoryKey,
    expected_state: &AgentState,
) -> Result<()> {
    let actual = state_tx(tx, &key.agent_id)?;
    if actual.as_ref() != Some(expected_state) {
        return Err(RuntimeStateTransitionConflict::concurrent_mutation(
            "agent_state",
            &key.agent_id,
        )
        .into());
    }
    Ok(())
}

fn validate_dispatch_tx(
    tx: &Transaction<'_>,
    key: &EpisodeMemoryKey,
    invocation: &EpisodeMemoryInvocation,
) -> Result<()> {
    let dispatch = turn_tx(tx, &key.actual_dispatch_turn_id)?
        .ok_or_else(|| anyhow!("episode memory dispatch turn is missing"))?;
    ensure!(
        dispatch.agent_id == key.agent_id && dispatch.turn_index == invocation.turn_index,
        "episode memory dispatch turn belongs to another scope"
    );
    ensure!(
        dispatch.input_message_ids.contains(&invocation.message_id)
            || dispatch
                .trigger
                .as_ref()
                .and_then(|trigger| trigger.message_id.as_deref())
                == Some(invocation.message_id.as_str()),
        "episode memory dispatch does not own its invocation message"
    );
    Ok(())
}

fn validate_unfinalized_builder_tx(
    tx: &Transaction<'_>,
    expected_state: &AgentState,
) -> Result<()> {
    if let Some(builder) = expected_state
        .working_memory
        .active_episode_builder
        .as_ref()
    {
        if episode_storage::load_episode_on(tx, &builder.id)?.is_some() {
            return Err(EpisodeMemoryError::LegacyEpisodeCollision {
                episode_id: builder.id.clone(),
            }
            .into());
        }
    }
    Ok(())
}

fn validate_memory_plan_tx(
    tx: &Transaction<'_>,
    command: &EpisodeMemoryTransitionCommand,
) -> Result<()> {
    let key = &command.key;
    if let Some(builder) = command
        .plan
        .candidate
        .working_memory
        .active_episode_builder
        .as_ref()
    {
        ensure!(
            command
                .plan
                .candidate
                .working_memory
                .active_episode_id
                .as_deref()
                == Some(builder.id.as_str()),
            "episode memory active builder alias mismatch"
        );
        validate_turn_sources(
            tx,
            &key.agent_id,
            builder.start_turn_index,
            builder.latest_turn_index,
            &builder.source_turn_ids,
        )?;
    } else {
        ensure!(
            command
                .plan
                .candidate
                .working_memory
                .active_episode_id
                .is_none(),
            "episode memory active alias has no builder"
        );
    }
    if let Some(episode) = command.plan.finalized_episode.as_ref() {
        ensure!(
            episode.agent_id == key.agent_id,
            "episode memory archive identity mismatch"
        );
        validate_turn_sources(
            tx,
            &key.agent_id,
            episode.start_turn_index,
            episode.end_turn_index,
            &episode.source_turn_ids,
        )?;
        let mut refs = BTreeSet::new();
        for source_ref in &episode.source_refs {
            let RuntimeRef::Turn { id } = RuntimeRef::parse(source_ref).map_err(|error| {
                anyhow!("invalid episode source ref: {}", error.validation_error())
            })?
            else {
                bail!("episode memory source ref is not a turn");
            };
            ensure!(
                episode.source_turn_ids.contains(&id) && refs.insert(id),
                "episode source refs do not match turn sources"
            );
        }
        ensure!(
            refs.len() == episode.source_turn_ids.len(),
            "episode source refs omit a turn source"
        );
    }
    Ok(())
}

fn validate_turn_sources(
    tx: &Transaction<'_>,
    agent_id: &str,
    start: u64,
    end: u64,
    sources: &[String],
) -> Result<()> {
    ensure!(start > 0 && end >= start, "episode turn range is invalid");
    let mut unique = BTreeSet::new();
    for source in sources {
        ensure!(unique.insert(source), "episode has duplicate turn sources");
        let turn = turn_tx(tx, source)?
            .ok_or_else(|| anyhow!("episode source turn is missing: {source}"))?;
        ensure!(
            turn.agent_id == agent_id && (start..=end).contains(&turn.turn_index),
            "episode source turn is outside its agent/range: {source}"
        );
    }
    Ok(())
}

fn turn_tx(tx: &Transaction<'_>, turn_id: &str) -> Result<Option<TurnRecord>> {
    tx.query_row(
        "SELECT payload_json FROM turn_records WHERE turn_id = ?1",
        [turn_id],
        |row| row.get::<_, String>(0),
    )
    .optional()?
    .map(|payload| serde_json::from_str(&payload).map_err(Into::into))
    .transpose()
}

fn insert_immutable_episode(tx: &Transaction<'_>, episode: &ContextEpisodeRecord) -> Result<()> {
    if let Some(existing) = episode_storage::load_episode_on(tx, &episode.id)? {
        return Err(if existing == *episode {
            EpisodeMemoryError::LegacyEpisodeCollision {
                episode_id: episode.id.clone(),
            }
        } else {
            EpisodeMemoryError::ImmutableEpisodeConflict {
                episode_id: episode.id.clone(),
            }
        }
        .into());
    }
    episode_storage::insert_finalized_episode_tx(tx, episode)
}

fn canonical_json(value: serde_json::Value) -> serde_json::Value {
    match value {
        serde_json::Value::Object(object) => {
            let sorted = object
                .into_iter()
                .map(|(key, value)| (key, canonical_json(value)))
                .collect::<std::collections::BTreeMap<_, _>>();
            serde_json::Value::Object(sorted.into_iter().collect())
        }
        serde_json::Value::Array(values) => {
            serde_json::Value::Array(values.into_iter().map(canonical_json).collect())
        }
        other => other,
    }
}

#[cfg(test)]
fn inject_fault(
    command: &EpisodeMemoryTransitionCommand,
    point: EpisodeMemoryFaultPoint,
) -> Result<()> {
    ensure!(
        command.fault != Some(point),
        "injected episode memory transaction fault at {point:?}"
    );
    Ok(())
}

#[cfg(holon_lib_test_shard = "b")]
#[cfg(test)]
mod tests;
