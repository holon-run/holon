use anyhow::{ensure, Result};
use rusqlite::Connection;

// Keep the upgrade/reopen tests on the same retirement set. TaskStatus child
// observers are not among the retired source-qualification tables.
const RETIRED_TASK_TABLES: &[&str] = &[
    "task_domain_seed_recovery_current",
    "task_domain_import_inventory",
    "task_domain_eligibility",
    "task_domain_captures",
    "task_domain_records",
    "task_message_sources",
    "task_message_order_headers",
    "task_message_source_inventory",
    "task_output_current_input_relations",
    "task_output_fixed_input_prunes",
    "task_query_task_members",
    "task_query_task_births",
    "task_query_birth_cursors",
    "task_query_task_inventory",
    "task_query_fixed_input_members",
    "task_query_fixed_messages",
    "task_query_fixed_results",
    "task_query_fixed_tasks",
    "task_query_fixed_manifests",
    "task_status_fixed_controls",
    "task_status_fixed_delegations",
    "task_status_source_inventory",
    "task_status_control_sources",
    "task_status_delegation_sources",
];

pub(crate) fn drop_retired_task_tables(conn: &Connection) -> Result<()> {
    for table in RETIRED_TASK_TABLES {
        conn.execute(&format!("DROP TABLE IF EXISTS {table}"), [])?;
    }
    Ok(())
}

pub(crate) fn ensure_retired_task_tables_absent(conn: &Connection) -> Result<()> {
    for table in RETIRED_TASK_TABLES {
        ensure!(
            !conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name=?1)",
                [table],
                |row| row.get::<_, bool>(0),
            )?,
            "reopen or runtime activity recreated {table}"
        );
    }
    Ok(())
}
