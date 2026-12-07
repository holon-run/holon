//! Scheduling qualification and explicit same-transaction preparation.
use holon_storage::schema::SCHEDULING_SCHEMA;

#[cfg(test)]
use super::context_inputs::ContextDurableRead;
use super::{context_inputs::ContextScopeFacts, repositories};
use crate::{
    runtime::{
        input_evidence_budget::{
            serialized_bytes, BudgetViewGuard, InputEvidenceBudgetLedger, InputMemoryCategory,
            OwnedBytesEstimate,
        },
        resident_input_evidence::{InputEvidenceFamily, InputEvidenceKey, InputEvidenceScope},
        resident_scheduling::*,
    },
    types::AgentRegistryStatus,
};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};
mod deletion_maintenance;
pub(crate) use deletion_maintenance::{DeletionSchedulingAck, DeletionSchedulingSelection};
mod cold_query;
mod token_discovery;
pub(crate) use cold_query::{
    load_cold_scheduling_query_tx, prepare_cold_scheduling_query_tx, read_cold_scheduling_scope_tx,
    ColdSchedulingQuery,
};
pub(crate) use token_discovery::{
    discover_external_trigger_token_tx, read_external_trigger_token_compatibility_tx,
    ExternalTriggerTokenLocator, ExternalTriggerTokenRecordRead,
};
mod loader;
mod ownership;
mod ownership_upgrade;
pub(in crate::runtime_db) use ownership_upgrade::{
    backfill_canonical_scheduling_ownership_tx, capture_fixed_checkpoint_on,
    capture_scheduling_seed_if_ready_tx, consume_scheduling_upgrade_tx,
};
#[cfg(test)]
pub(in crate::runtime_db) mod material_cost_fixture;
mod pending_wake;
mod seed_maintenance;
mod selector_sql;
pub(in crate::runtime_db) mod startup_maintenance;
mod stored;
pub(crate) use startup_maintenance::{StartupSchedulingAck, StartupSchedulingMaterial};
#[cfg(test)]
mod tests;
#[cfg(holon_lib_test_shard = "b")]
#[cfg(test)]
mod trigger_writer_tests;
mod writes;
pub(crate) use loader::{
    load_scheduling_domain_snapshot_tx, load_scheduling_with_context_scope_tx,
    prepare_original_scheduling_recovery_snapshot_tx, prepare_scheduling_domain_snapshot_tx,
    prepare_scheduling_with_context_scope_tx,
};
pub(crate) use writes::ExternalTriggerWriterObservation;
pub(crate) use writes::{
    prepare_bootstrap_wake_normalization_tx, prepare_existing_scheduling_maintenance_tx,
    prepare_original_scheduling_cleanup_tx, prepare_scheduling_write_tx,
    prepare_scheduling_write_with_memory_budget_tx, register_existing_scheduling_cleanup_tx,
    register_existing_scheduling_maintenance_tx, register_scheduling_writes_tx,
    register_scheduling_writes_with_memory_budget_tx, reserve_scheduling_write_keys_tx,
    CommittedSchedulingFacts, ExistingSchedulingMaintenanceProof, SchedulingMaintenanceAck,
    SchedulingScopeInvalidation, SchedulingWriteProof,
};

const MAX_RECORDS: usize = 65_536;
const MAX_BYTES: usize = 64 * 1024 * 1024;
#[derive(Debug, thiserror::Error)]
pub(crate) enum SchedulingSnapshotError {
    #[error("Scheduling needs preparation: {0:?}")]
    NeedsPreparation(SchedulingKey),
    #[error("Scheduling canonical body/projection changed: {0:?}")]
    CanonicalChanged(SchedulingKey),
    #[error("Scheduling record belongs to a foreign owner: {0:?}")]
    ForeignRecord(SchedulingKey),
    #[error("Scheduling scope retired or lacks State")]
    RetiredScope,
    #[error("Scheduling legacy import not sealed")]
    LegacyImportPending,
    #[error("Scheduling revision mismatch: expected {expected}, actual {actual:?}")]
    RevisionMismatch { expected: u64, actual: Option<u64> },
    #[error("Scheduling ResourceExhausted: {0}")]
    ResourceExhausted(&'static str),
}
#[derive(Debug, Clone)]
pub(crate) struct SchedulingDomainLoadRequest {
    pub capture: SchedulingCaptureRequest,
    pub record_limit: usize,
    pub byte_limit: usize,
}
#[derive(Debug)]
pub(crate) struct SchedulingCurrentSnapshot {
    pub facts: ContextScopeFacts,
    pub resident: ResidentSchedulingDomain,
    pub input_roots: BTreeSet<InputEvidenceKey>,
    pub(crate) material_usage: (usize, usize),
    pub(crate) _read_material: Vec<Arc<BudgetViewGuard>>,
}
#[derive(Debug)]
pub(crate) enum SchedulingBootstrapSnapshot {
    Current(Box<SchedulingCurrentSnapshot>),
    Retired {
        // Original negative-read provenance, never successor or Ready authority.
        _scope: InputEvidenceScope,
        _read_material: Vec<Arc<BudgetViewGuard>>,
    },
}
impl SchedulingBootstrapSnapshot {
    pub(crate) fn require_current(self) -> Result<SchedulingCurrentSnapshot> {
        match self {
            Self::Current(x) => Ok(*x),
            Self::Retired { .. } => Err(SchedulingSnapshotError::RetiredScope.into()),
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(in crate::runtime_db) struct SchedulingContinuityCheckpoint {
    pub policy_version: u32,
    pub inventory_id: String,
    pub agent_id: String,
    pub observed_tables: BTreeSet<SchedulingFamily>,
    pub member_count: u64,
    pub metadata_bytes: u64,
    pub content_digest: String,
}
fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
fn family_name(f: SchedulingFamily) -> &'static str {
    match f {
        SchedulingFamily::Timer => "timer",
        SchedulingFamily::TimerWake => "timer_wake",
        SchedulingFamily::ExternalTrigger => "external_trigger",
    }
}

fn observe_material(
    records: usize,
    bytes: usize,
    request: &SchedulingDomainLoadRequest,
) -> Result<()> {
    tracing::trace!(records, bytes, ?request, "Scheduling material observation");
    Ok(())
}
struct Material<'a, 'memory> {
    scope: &'a InputEvidenceScope,
    request: &'a SchedulingDomainLoadRequest,
    ledger: &'a InputEvidenceBudgetLedger,
    bytes: usize,
    records: usize,
    guards: Vec<Arc<BudgetViewGuard>>,
    memory_budget: Option<&'memory mut super::dispatch_memory::DispatchMemoryTransactionBudget>,
}
impl<'a, 'memory> Material<'a, 'memory> {
    fn new(
        scope: &'a InputEvidenceScope,
        request: &'a SchedulingDomainLoadRequest,
        ledger: &'a InputEvidenceBudgetLedger,
    ) -> Self {
        Self {
            scope,
            request,
            ledger,
            bytes: 0,
            records: 0,
            guards: Vec::new(),
            memory_budget: None,
        }
    }
    fn charge(&mut self, bytes: usize, records: usize) -> Result<()> {
        let phase_bytes = bytes
            .checked_add(self.scope.agent_id.len())
            .and_then(|n| n.checked_add(128))
            .context("Scheduling guard metadata overflow")?;
        let phase_records = records;
        let bytes = phase_bytes
            .checked_mul(8)
            .context("Scheduling read bytes overflow")?;
        let records = records
            .checked_mul(8)
            .context("Scheduling read records overflow")?;
        self.bytes = self
            .bytes
            .checked_add(bytes)
            .context("Scheduling combined bytes overflow")?;
        self.records = self
            .records
            .checked_add(records)
            .context("Scheduling combined records overflow")?;
        observe_material(self.records, self.bytes, self.request)?;
        crate::diagnostics::resource_io::charge_owned_metadata(
            u64::try_from(phase_bytes)?,
            phase_records,
        )?;
        if let Some(memory) = &mut self.memory_budget {
            memory.additional_material(bytes, records, 1)?;
        }
        if let Some(guard) =
            crate::diagnostics::resource_io::ResourceReadMaterial::active_owned_guard(
                self.ledger,
                self.scope,
            )?
        {
            // The phase already owns the charged bytes. Retain that view, not
            // a second ledger allocation for the same owning material.
            if !self.guards.iter().any(|held| Arc::ptr_eq(held, &guard)) {
                self.guards.push(guard);
            }
        } else {
            self.guards.push(self.ledger.register_owned_bytes(
                self.scope,
                InputMemoryCategory::Candidate,
                OwnedBytesEstimate {
                    payload_bytes: u64::try_from(bytes)?,
                    metadata_estimate_bytes: 0,
                },
            )?);
        }
        Ok(())
    }
}
// The #3793 shadow alias rows (`scheduling_domain_records`) are retired (#4932):
// Membership follows the canonical row plus `agent_id`/`identity_incarnation`;
// the integer domain revision stays in `scheduling_domain_current`.
fn ensure_sealed_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    material: &mut Material<'_, '_>,
) -> Result<()> {
    continuity_sealed(tx, scope, material).map(|_| ())
}

fn continuity_sealed(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    material: &mut Material<'_, '_>,
) -> Result<Option<String>> {
    let size: usize = tx.query_row(
        "SELECT COALESCE(SUM(length(CAST(mode AS BLOB))+COALESCE(length(CAST(seed_id AS BLOB)),0)),0) FROM agent_episode_continuity WHERE agent_id=?1 AND identity_incarnation=?2 AND policy_version=1",
        params![scope.agent_id, scope.identity_incarnation],
        |r| r.get(0),
    )?;
    material.charge(size, 1)?;
    let (mode, seed): (String, Option<String>) = tx.query_row(
        "SELECT mode,seed_id FROM agent_episode_continuity WHERE agent_id=?1 AND identity_incarnation=?2 AND policy_version=1",
        params![scope.agent_id, scope.identity_incarnation],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    if mode == "fresh_empty" {
        ensure!(seed.is_none(), "Fresh Scheduling binding has a seed");
        return Ok(None);
    }
    ensure!(
        mode == "legacy_adopted",
        "invalid Scheduling continuity mode"
    );
    let seed = seed.context("legacy Scheduling seed missing")?;
    let (seed_matches, sealed): (bool, bool) = tx.query_row(
        "SELECT agent_id=?2 AND (identity_incarnation IS NULL OR identity_incarnation=?3),NOT import_required OR EXISTS(SELECT 1 FROM episode_continuity_imports i WHERE i.seed_id=s.seed_id) FROM episode_continuity_seeds s WHERE seed_id=?1",
        params![seed, scope.agent_id, scope.identity_incarnation],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    ensure!(seed_matches, "Scheduling original seed scope differs");
    ensure!(sealed, SchedulingSnapshotError::LegacyImportPending);
    Ok(Some(seed))
}
