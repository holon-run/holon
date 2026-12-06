//! Exclusive pre-activation maintenance never publishes unbound addresses.
use super::*;
use crate::runtime_db::input_evidence_snapshot::legacy_recovery::{
    legacy_seed_recovery_scope_tx, ExclusiveStartupInputRecovery, LegacySeedRecoveryScope,
};

pub(crate) struct UnboundTaskMaintenanceProof<'tx, 'connection, 'lease> {
    tx: &'tx Transaction<'connection>,
    cap: &'tx ExclusiveStartupInputRecovery<'lease>,
    seed: LegacySeedRecoveryScope,
    before: BTreeMap<TaskKey, StoredTask>,
}
#[derive(Debug)]
pub(crate) struct SeedTaskMaintenanceAck {
    pub seed: LegacySeedRecoveryScope,
    pub actual_fixed_keys: BTreeSet<TaskKey>,
}

/// Lengths only. The original actor owns its actual shared-ledger preparation
/// guard; this API does not invent an identity incarnation for an unbound seed.
pub(crate) fn unbound_task_maintenance_material_tx(
    tx: &Transaction<'_>,
    seed: &LegacySeedRecoveryScope,
    keys: &BTreeSet<TaskKey>,
) -> Result<TaskMaintenanceMaterial> {
    let mut bytes = read_preparation::encoded_metadata_bytes(seed)?;
    for key in keys {
        let n = checkpoint_material_size_on(tx, key)?.unwrap_or_default();
        bytes = bytes
            .checked_add(n)
            .and_then(|n| n.checked_add(key.id.len() + 768))
            .context("unbound Task material overflow")?;
        observe_material(keys.len() + 1, bytes, None)?;
    }
    let bytes = bytes
        .checked_mul(8)
        .context("unbound Task copies overflow")?;
    let records = (keys.len() + 1)
        .checked_mul(8)
        .context("unbound Task count overflow")?;
    observe_material(records, bytes, None)?;
    Ok(TaskMaintenanceMaterial { bytes, records })
}
fn validate_seed_tx(tx: &Transaction<'_>, seed: &LegacySeedRecoveryScope) -> Result<()> {
    ensure!(
        legacy_seed_recovery_scope_tx(tx, &seed.agent_id)? == *seed,
        "unbound Task fixed seed changed/bound"
    );
    Ok(())
}
/// Check only the existing raw addresses of this cleanup, never publish them.
pub(crate) fn qualified_unbound_task_maintenance_keys_tx(
    tx: &Transaction<'_>,
    cap: &ExclusiveStartupInputRecovery<'_>,
    seed: &LegacySeedRecoveryScope,
    keys: &BTreeSet<TaskKey>,
) -> Result<BTreeSet<TaskKey>> {
    cap.validate_transaction(tx)?;
    ensure!(
        legacy_seed_recovery_scope_tx(tx, &seed.agent_id)? == *seed,
        "unbound Task fixed seed changed/bound"
    );
    observe_material(
        keys.len(),
        keys.iter().map(|key| key.id.len() + 128).sum(),
        None,
    )?;
    let mut qualified = BTreeSet::new();
    for key in keys {
        if is_raw_owned_address(tx, &seed.agent_id, key)? {
            qualified.insert(key.clone());
        }
    }
    Ok(qualified)
}
pub(crate) fn prepare_unbound_task_maintenance_tx<'tx, 'connection, 'lease>(
    tx: &'tx Transaction<'connection>,
    cap: &'tx ExclusiveStartupInputRecovery<'lease>,
    seed: &LegacySeedRecoveryScope,
    keys: &BTreeSet<TaskKey>,
) -> Result<UnboundTaskMaintenanceProof<'tx, 'connection, 'lease>> {
    cap.validate_transaction(tx)?;
    unbound_task_maintenance_material_tx(tx, seed, keys)?;
    validate_seed_tx(tx, seed)?;
    lengths(tx, keys, None)?;
    let mut before = BTreeMap::new();
    for key in keys {
        ensure!(
            is_raw_owned_address(tx, &seed.agent_id, key)?,
            "unbound Task target is not an unowned same-agent address"
        );
        let actual = stored_on(tx, &seed.agent_id, key)?.context("unbound Task body missing")?;
        before.insert(key.clone(), actual);
    }
    Ok(UnboundTaskMaintenanceProof {
        tx,
        cap,
        seed: seed.clone(),
        before,
    })
}
pub(crate) fn register_unbound_task_maintenance_tx(
    tx: &Transaction<'_>,
    proof: UnboundTaskMaintenanceProof<'_, '_, '_>,
    actual_keys: &BTreeSet<TaskKey>,
) -> Result<SeedTaskMaintenanceAck> {
    ensure!(
        std::ptr::eq(tx, proof.tx),
        "unbound Task proof belongs to another transaction"
    );
    proof.cap.validate_transaction(tx)?;
    validate_seed_tx(tx, &proof.seed)?;
    ensure!(
        actual_keys.iter().all(|key| proof.before.contains_key(key)),
        "unbound Task actual writes exceed fixed pre-SQL footprint"
    );
    lengths(tx, actual_keys, None)?;
    for key in actual_keys {
        ensure!(
            is_raw_owned_address(tx, &proof.seed.agent_id, key)?,
            "unbound Task maintenance changed ownership"
        );
        stored_on(tx, &proof.seed.agent_id, key)?
            .context("unbound Task body missing after maintenance")?;
    }
    Ok(SeedTaskMaintenanceAck {
        seed: proof.seed,
        actual_fixed_keys: actual_keys.clone(),
    })
}
