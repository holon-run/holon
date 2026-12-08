//! Relinquish only a finished local wait whose complete original recovery is durable.
use super::{OriginalChildTaskAddress, OriginalChildTaskTarget};
use crate::runtime::OriginalChildTaskProducer;
use crate::runtime_db::{command_task_terminal as owner, task_snapshot as tasks};
use anyhow::Result;
use rusqlite::Transaction;
use std::sync::Arc;

/// This records the bootstrap responsibility, not a resumed monitor or Ready.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OriginalChildMonitorRecoveryDisposition {
    RecheckExistingTarget,
    InterruptedUnavailableTarget,
}
pub(crate) struct OriginalChildMonitorRecoveryHandoff {
    original: OriginalChildTaskAddress,
    _disposition: OriginalChildMonitorRecoveryDisposition,
    _target: Arc<OriginalChildTaskTarget>,
}
impl OriginalChildMonitorRecoveryHandoff {
    pub(crate) fn matches_original(&self, source: &OriginalChildTaskProducer) -> bool {
        &self.original == source.address()
    }
    #[cfg(test)]
    pub(crate) fn disposition(&self) -> OriginalChildMonitorRecoveryDisposition {
        self._disposition
    }
}
pub(crate) fn observe_original_child_monitor_recovery_handoff_tx(
    tx: &Transaction<'_>,
    source: &OriginalChildTaskProducer,
) -> Result<Option<OriginalChildMonitorRecoveryHandoff>> {
    let Some(target) = source.monitor_recovery_target()? else {
        return Ok(None);
    };
    let scope = &source.address().scope;
    let observed = owner::observe_original_owner_tx(tx, scope)?;
    if observed.mode != owner::CommandTaskTerminalInstallMode::Current {
        return Ok(None);
    };
    let keys = std::collections::BTreeSet::from([source.address().admitted.key.clone()]);
    let before = tasks::prepare_existing_task_maintenance_tx(tx, scope, &keys)?;
    let task = before.qualified_task_before(&source.address().admitted.key.id)?;
    // A full current canonical before is required; raw tail Task or a selector
    // alone can never discharge the original monitor responsibility.
    if !source.validate_durable_monitor_recovery(task, &target)? {
        return Ok(None);
    };
    let target_exists: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM agent_identities WHERE agent_id=?1)",
        [target.target_id()],
        |row| row.get(0),
    )?;
    if !target_exists {
        // The complete exact Task still owns target/baseline/delivery/artifact.
        // Bootstrap's existing !reusable branch retains it as Interrupted;
        // absence is not proof of a child result or filesystem cleanup.
        return Ok(Some(OriginalChildMonitorRecoveryHandoff {
            original: source.address().clone(),
            _disposition: OriginalChildMonitorRecoveryDisposition::InterruptedUnavailableTarget,
            _target: target,
        }));
    }
    let fresh = super::bind_original_child_target_tx(
        tx,
        source,
        target.target_id(),
        target.recovery_delivery_id(),
        target.recovery_turn_baseline(),
    )?;
    if !target.same_target(&fresh) {
        anyhow::bail!("monitor recovery target changed its original incarnation/association")
    };
    if !source.validate_durable_monitor_recovery(task, &fresh)? {
        return Ok(None);
    };
    let active: bool = tx.query_row(
        "SELECT status='active' FROM agent_identities WHERE agent_id=?1",
        [target.target_id()],
        |row| row.get(0),
    )?;
    let disposition = if active {
        OriginalChildMonitorRecoveryDisposition::RecheckExistingTarget
    } else {
        OriginalChildMonitorRecoveryDisposition::InterruptedUnavailableTarget
    };
    Ok(Some(OriginalChildMonitorRecoveryHandoff {
        original: source.address().clone(),
        _disposition: disposition,
        _target: fresh,
    }))
}
