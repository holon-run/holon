//! Read-only original memory evidence for a Stop-owned provider-pause ACK.
use super::*;
use crate::{
    runtime::{
        input_evidence_budget::InputEvidenceBudgetLedger,
        resident_input_evidence::InputEvidenceScope,
    },
    runtime_db::{
        control_transition::CanonicalStoppedRunProof,
        dispatch_memory::{self, DispatchMemoryBinding, DispatchMemoryRecord},
        episode_memory::{EpisodeMemoryInvocation, EpisodeMemoryKey},
        input_mutation_receipts::canonical_command_digest,
    },
};

/// Sealed observation, not a Finish, absence exemption or producer-ended proof.
#[derive(Debug, serde::Serialize)]
pub(crate) struct StoppedProviderPauseMemory {
    original_digest: String,
    observed: Observation,
}

#[derive(Debug, PartialEq, Eq, serde::Serialize)]
enum Observation {
    ClaimOnly,
    Dispatch {
        key: EpisodeMemoryKey,
        invocation: EpisodeMemoryInvocation,
        run_id: String,
        binding: Option<DispatchMemoryBinding>,
        record_digest: Option<String>,
        legacy: bool,
    },
}

fn original_digest(frozen: &FrozenStoppedProviderPause) -> Result<String> {
    canonical_command_digest(&(
        &frozen.agent_id,
        frozen.identity_incarnation,
        frozen.owner_epoch,
        &frozen.run_id,
        &frozen.runtime_lease_id,
        &frozen.activation_id,
        &frozen.source,
        &frozen.pause,
    ))
}

impl StoppedProviderPauseMemory {
    pub(super) fn require_original(&self, frozen: &FrozenStoppedProviderPause) -> Result<()> {
        ensure!(
            self.original_digest == original_digest(frozen)?,
            "stopped memory observation differs from its original ACK"
        );
        Ok(())
    }
}

pub(crate) fn load_stopped_provider_pause_memory_tx(
    tx: &Transaction<'_>,
    ack: &StoppedProviderPauseAck<'_>,
    scope: &InputEvidenceScope,
    _ledger: &InputEvidenceBudgetLedger,
) -> Result<StoppedProviderPauseMemory> {
    let frozen = ack.frozen;
    ensure!(
        scope.agent_id == frozen.agent_id
            && scope.identity_incarnation == frozen.identity_incarnation,
        "stopped memory observation has another scope"
    );
    let proof = crate::runtime_db::control_transition::find_committed_control_stop_for_run_tx(
        tx,
        &frozen.stopped_run(),
    )?
    .context("stopped memory observation has no canonical Stop proof")?;
    proof.require_same_transaction(tx)?;
    frozen.require_original_ack_shape_tx(tx, ack.queue)?;
    ensure!(
        read_parking(tx, &frozen.agent_id, &frozen.source.id)?.as_ref()
            == Some(&frozen.pause.parking),
        "stopped provider pause parking changed before memory observation"
    );
    Ok(StoppedProviderPauseMemory {
        original_digest: original_digest(frozen)?,
        observed: observe_tx(tx, frozen, &proof)?,
    })
}

fn observe_tx(
    tx: &Transaction<'_>,
    frozen: &FrozenStoppedProviderPause,
    proof: &CanonicalStoppedRunProof<'_>,
) -> Result<Observation> {
    proof.require_same_transaction(tx)?;
    let Some(dispatch) = proof.dispatch() else {
        // The proof validated the original run has no Turn. Orphaned seeds
        // cannot be interpreted as a claim-only absence exemption.
        let orphaned: bool = tx.query_row(
            "SELECT EXISTS(
               SELECT 1 FROM dispatch_memory_checkpoints c
               WHERE c.agent_id=?1 AND c.identity_incarnation=?2 AND c.source_message_id=?3
                 AND NOT EXISTS(SELECT 1 FROM turn_records t WHERE t.turn_id=c.turn_id)
               UNION ALL SELECT 1 FROM dispatch_memory_legacy_dispatches c
               WHERE c.agent_id=?1 AND c.identity_incarnation=?2 AND c.source_message_id=?3
                 AND NOT EXISTS(SELECT 1 FROM turn_records t WHERE t.turn_id=c.turn_id))",
            params![
                frozen.agent_id,
                frozen.identity_incarnation,
                frozen.source.id
            ],
            |row| row.get(0),
        )?;
        ensure!(
            !orphaned,
            "claim-only stopped ACK has an orphaned memory address"
        );
        return Ok(Observation::ClaimOnly);
    };
    let scope = InputEvidenceScope {
        agent_id: frozen.agent_id.clone(),
        identity_incarnation: frozen.identity_incarnation,
    };
    let key = EpisodeMemoryKey {
        agent_id: scope.agent_id.clone(),
        identity_incarnation: scope.identity_incarnation,
        actual_dispatch_turn_id: dispatch.turn_id().to_owned(),
    };
    let invocation = EpisodeMemoryInvocation {
        message_id: frozen.source.id.clone(),
        turn_index: dispatch.turn_index(),
    };
    proof.matches_memory_dispatch(&key, &invocation)?;
    // The canonical Stop proof already validated this exact Turn's original
    // run/source. This reader never uses the stopped current State's None run.
    let binding =
        dispatch_memory::load_dispatch_memory_binding_by_turn_tx(tx, &scope, dispatch.turn_id())?;
    if let Some(binding) = &binding {
        proof.matches_memory_dispatch(binding.key(), binding.invocation())?;
    }
    let record = dispatch_memory::load_dispatch_memory_tx(tx, &key, &invocation)?;
    let legacy = dispatch_memory::is_legacy_dispatch_tx(tx, &key, &invocation)?;
    ensure!(
        binding.is_some()
            || matches!(&record, Some(DispatchMemoryRecord::Done { .. }))
            || (record.is_none() && legacy),
        "stopped ACK has no validated seed, Done or legacy memory identity"
    );
    Ok(Observation::Dispatch {
        key,
        invocation,
        run_id: frozen.run_id.clone(),
        binding,
        record_digest: record.as_ref().map(canonical_command_digest).transpose()?,
        legacy,
    })
}

pub(super) fn revalidate_tx(
    tx: &Transaction<'_>,
    frozen: &FrozenStoppedProviderPause,
    proof: &CanonicalStoppedRunProof<'_>,
) -> Result<()> {
    let memory = frozen
        .memory
        .as_ref()
        .context("stopped ACK omitted its memory observation")?;
    memory.require_original(frozen)?;
    ensure!(
        memory.observed == observe_tx(tx, frozen, proof)?,
        "stopped ACK memory identity changed after preparation"
    );
    Ok(())
}
