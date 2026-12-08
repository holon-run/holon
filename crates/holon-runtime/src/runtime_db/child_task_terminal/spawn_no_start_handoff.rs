//! No new journal or Ready: the complete original Task retains an unstarted command.
use super::OriginalChildTaskAddress;
use crate::runtime::{OriginalChildSpawnNoStart, OriginalChildTaskProducer};
use crate::runtime_db::{command_task_terminal as owner, task_snapshot as tasks};
use anyhow::{ensure, Result};
use rusqlite::Transaction;

pub(crate) struct OriginalChildSpawnNoStartHandoff {
    original: OriginalChildTaskAddress,
}
impl OriginalChildSpawnNoStartHandoff {
    pub(crate) fn matches_original(&self, source: &OriginalChildTaskProducer) -> bool {
        &self.original == source.address()
    }
}
pub(crate) fn observe_original_child_spawn_no_start_handoff_tx(
    tx: &Transaction<'_>,
    source: &OriginalChildTaskProducer,
    token: &OriginalChildSpawnNoStart,
) -> Result<Option<OriginalChildSpawnNoStartHandoff>> {
    ensure!(
        token.matches_original(source),
        "unstarted recovery token differs"
    );
    let scope = &source.address().scope;
    let observed = owner::observe_original_owner_tx(tx, scope)?;
    if observed.mode != owner::CommandTaskTerminalInstallMode::Current {
        return Ok(None);
    };
    let keys = std::collections::BTreeSet::from([source.address().admitted.key.clone()]);
    let qualified = tasks::prepare_existing_task_maintenance_tx(tx, scope, &keys)?;
    let task = qualified.qualified_task_before(&source.address().admitted.key.id)?;
    token.validate_durable_task(source, task)?;
    Ok(Some(OriginalChildSpawnNoStartHandoff {
        original: source.address().clone(),
    }))
}
