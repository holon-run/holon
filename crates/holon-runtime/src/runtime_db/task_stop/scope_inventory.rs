//! Startup discovery of original scopes; no State, Task or signal permission.
use super::*;
use crate::runtime_db::task_snapshot::TaskSnapshotError;

pub(crate) struct PendingTaskStopScopeInventory {
    scopes: Vec<(InputEvidenceScope, usize)>,
    _pending_effect_count: usize,
}
impl PendingTaskStopScopeInventory {
    pub(crate) fn scopes(&self) -> impl ExactSizeIterator<Item = (&InputEvidenceScope, usize)> {
        self.scopes.iter().map(|(scope, count)| (scope, *count))
    }
    #[cfg(test)]
    pub(crate) fn pending_effect_count(&self) -> usize {
        self._pending_effect_count
    }
}

#[cfg(test)]
pub(crate) fn pending_task_stop_scope_inventory_tx(
    tx: &Transaction<'_>,
) -> Result<PendingTaskStopScopeInventory> {
    pending_scope_inventory_inner_tx(tx, false)
}

/// Host metadata has no agent identity or incarnation authority.
pub(crate) fn pending_task_stop_host_scope_inventory_tx(
    tx: &Transaction<'_>,
) -> Result<PendingTaskStopScopeInventory> {
    pending_scope_inventory_inner_tx(tx, true)
}

fn pending_scope_inventory_inner_tx(
    tx: &Transaction<'_>,
    filter_known_owners: bool,
) -> Result<PendingTaskStopScopeInventory> {
    // The Host may continue exact obligations of a known retired generation,
    // but detached Stop rows do not supply ownership on their own.
    let owner_filter = if filter_known_owners {
        "AND EXISTS (
            SELECT 1 FROM agent_identities AS identity
            WHERE identity.agent_id = task_stop_effects.agent_id
              AND COALESCE(json_extract(identity.payload_json, '$.incarnation'), 1)
                  >= task_stop_effects.identity_incarnation
        )"
    } else {
        ""
    };
    let exhausted = || TaskSnapshotError::ResourceExhausted("Stop startup scope inventory");
    let mut statement = tx.prepare(&format!(
        "SELECT agent_id,identity_incarnation,COUNT(*) FROM task_stop_effects
         WHERE {STOP_PENDING} {owner_filter}
         GROUP BY agent_id,identity_incarnation
         ORDER BY agent_id,identity_incarnation"
    ))?;
    let rows = statement.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, u64>(1)?,
            r.get::<_, usize>(2)?,
        ))
    })?;
    let mut scopes = Vec::new();
    let mut actual_effects = 0usize;
    for row in rows {
        let (agent_id, identity_incarnation, count) = row?;
        ensure!(
            !agent_id.is_empty() && identity_incarnation > 0 && count > 0,
            "Stop scope inventory projection corrupt"
        );
        actual_effects = actual_effects.checked_add(count).context(exhausted())?;
        scopes.push((
            InputEvidenceScope {
                agent_id,
                identity_incarnation,
            },
            count,
        ));
    }
    Ok(PendingTaskStopScopeInventory {
        scopes,
        _pending_effect_count: actual_effects,
    })
}
