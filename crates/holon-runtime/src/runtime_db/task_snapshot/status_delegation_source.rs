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
mod tests {
    use super::*;
    use crate::types::{WorkItemDelegationRecord, WorkItemDelegationState};

    fn delegation() -> WorkItemDelegationRecord {
        let at = super::super::tests::at();
        WorkItemDelegationRecord {
            delegation_id: "original-delegation".into(),
            parent_agent_id: "another-parent".into(),
            parent_work_item_id: "original-parent-work".into(),
            child_agent_id: "shared-child".into(),
            child_work_item_id: "original-child-work".into(),
            state: WorkItemDelegationState::Open,
            result_summary: Some("not status metadata".repeat(1024)),
            created_at: at,
            updated_at: at,
        }
    }

    fn header(db: &super::super::super::RuntimeDb) -> Result<(String, String, String)> {
        Ok(db.connection()?.query_row(
            "SELECT child_agent_id,parent_work_item_id,child_work_item_id FROM work_item_delegations WHERE delegation_id='original-delegation'",
            [], |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?)),
        )?)
    }

    #[test]
    fn actual_delegation_ack_needs_no_status_source_table() -> Result<()> {
        let (_home, db) = super::super::tests::fresh()?;
        db.connection()?
            .execute_batch("DROP TABLE IF EXISTS task_status_delegation_sources;")?;
        let mut original = delegation();
        original.updated_at += chrono::Duration::seconds(1);
        db.work_item_delegations().upsert(&original)?;
        assert_eq!(
            header(&db)?,
            (
                "shared-child".into(),
                "original-parent-work".into(),
                "original-child-work".into()
            )
        );
        db.work_item_delegations().upsert(&delegation())?;
        assert_eq!(header(&db)?.1, "original-parent-work");
        let mut next = original.clone();
        next.updated_at += chrono::Duration::seconds(1);
        next.parent_work_item_id = "next-parent-work".into();
        next.child_agent_id = "next-child".into();
        db.work_item_delegations().upsert(&next)?;
        assert_eq!(
            header(&db)?,
            (
                "next-child".into(),
                "next-parent-work".into(),
                "original-child-work".into()
            )
        );
        Ok(())
    }
}
