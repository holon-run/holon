//! Check the actual canonical delegation write, without mirroring its header.
use super::*;
use crate::runtime_db::repositories::OriginalDelegationWrite;

pub(in crate::runtime_db) fn register_delegation_write_tx(
    tx: &Transaction<'_>,
    observed: &OriginalDelegationWrite<'_, '_>,
) -> Result<()> {
    let id = observed.source_in(tx)?;
    let stored: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM work_item_delegations WHERE delegation_id=?1)",
        [id],
        |r| r.get(0),
    )?;
    ensure!(stored, "Delegation ACK omitted its stored metadata");
    Ok(())
}

#[cfg(holon_lib_test_shard = "b")]
#[cfg(test)]
mod tests;
