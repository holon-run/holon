use anyhow::Result;
use holon_domain::*;
use rusqlite::{params, TransactionBehavior};

use super::registry_connection;
use crate::agent_registry::list::collect_agent_list_posture_rows_filtered;
use crate::agent_state::upsert_agent_state_at_tx;
use crate::codec::{enum_string, timestamp};
use crate::work_item::insert_new_work_item_tx;

#[test]
fn zero_history_window_skips_ranking_and_preserves_live_facts() -> Result<()> {
    use rusqlite::hooks::{AuthAction, AuthContext, Authorization};

    let mut connection = registry_connection()?;
    let agent_id = "zero-window-agent";
    let now = chrono::Utc::now();
    let tx = connection.transaction()?;
    upsert_agent_state_at_tx(&tx, &AgentState::new(agent_id), now, |_| Ok(()), |_| Ok(()))?;
    let queued = QueueEntryRecord {
        message_id: "queued-input".into(),
        agent_id: agent_id.into(),
        priority: Priority::Normal,
        status: QueueEntryStatus::Queued,
        created_at: now,
        updated_at: now,
    };
    tx.execute(
        "INSERT INTO queue_entries (
            message_id, agent_id, priority, status, created_at, updated_at, payload_json
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?5, ?6)",
        params![
            queued.message_id,
            queued.agent_id,
            enum_string(&queued.priority)?,
            enum_string(&queued.status)?,
            timestamp(now),
            serde_json::to_string(&queued)?,
        ],
    )?;
    let open = WorkItemRecord::new(agent_id, "open item", WorkItemState::Open);
    insert_new_work_item_tx(&tx, &open)?;
    insert_new_work_item_tx(
        &tx,
        &WorkItemRecord::new(agent_id, "completed item", WorkItemState::Completed),
    )?;
    let trigger = ExternalTriggerRecord {
        external_trigger_id: "active-trigger".into(),
        target_agent_id: agent_id.into(),
        scope: ExternalTriggerScope::Agent,
        delivery_mode: CallbackDeliveryMode::WakeHint,
        token: None,
        token_hash: "hash".into(),
        status: ExternalTriggerStatus::Active,
        created_at: now,
        revoked_at: None,
        last_delivered_at: None,
        delivery_count: 0,
    };
    tx.execute(
        "INSERT INTO external_triggers (
            external_trigger_id, target_agent_id, token_hash, status, created_at, payload_json
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            trigger.external_trigger_id,
            trigger.target_agent_id,
            trigger.token_hash,
            enum_string(&trigger.status)?,
            timestamp(now),
            serde_json::to_string(&trigger)?,
        ],
    )?;
    tx.commit()?;
    let agent_ids = [agent_id.to_owned()];
    connection.authorizer(Some(|context: AuthContext<'_>| match context.action {
        AuthAction::Function { function_name }
            if function_name.eq_ignore_ascii_case("row_number") =>
        {
            Authorization::Deny
        }
        AuthAction::Read {
            table_name,
            column_name,
            ..
        } if table_name == "work_items" && column_name == "updated_at" => Authorization::Deny,
        _ => Authorization::Allow,
    }));
    let tx = connection.transaction_with_behavior(TransactionBehavior::Deferred)?;
    for status in [RecordListStatus::All, RecordListStatus::Terminal] {
        let rows = collect_agent_list_posture_rows_filtered(&tx, &agent_ids, status, 0)?;
        let row = &rows.rows[0];
        assert!(row.agent_state_json.is_some());
        assert!(row.has_queued_input);
        let facts = row
            .facts
            .as_ref()
            .map_err(|error| anyhow::anyhow!("{error}"))?;
        assert!(facts.has_queued_input);
        if status == RecordListStatus::All {
            assert_eq!(facts.open_work_items, vec![open.clone()]);
        } else {
            assert!(facts.open_work_items.is_empty());
        }
        assert!(facts.non_open_work_items.is_empty());
        assert_eq!(facts.external_triggers.len(), 1);
        assert_eq!(
            facts.external_triggers[0].external_trigger_id,
            "active-trigger"
        );
        // Nonzero history must still execute ranking, proving the guard detects it.
        let error = collect_agent_list_posture_rows_filtered(&tx, &agent_ids, status, 1)
            .err()
            .expect("history ranking must be denied");
        let message = error.to_string().to_ascii_lowercase();
        assert!(
            message.contains("prohibited")
                || message.contains("not authorized")
                || message.contains("row_number"),
            "{error}"
        );
    }
    let rows =
        collect_agent_list_posture_rows_filtered(&tx, &agent_ids, RecordListStatus::Active, 1)?;
    let facts = rows.rows[0]
        .facts
        .as_ref()
        .map_err(|error| anyhow::anyhow!("{error}"))?;
    assert_eq!(facts.open_work_items, vec![open]);
    assert!(facts.non_open_work_items.is_empty());
    Ok(())
}

#[test]
fn single_agent_work_queue_snapshot_bounds_non_open_scan_and_matches_batch_order() -> Result<()> {
    use std::sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    };

    use crate::agent_registry::list::read_work_queue_snapshot_filtered;

    fn seed_agent_history(
        connection: &mut rusqlite::Connection,
        agent_id: &str,
        completed_count: usize,
    ) -> Result<()> {
        let base: chrono::DateTime<chrono::Utc> = "2026-06-15T12:00:00Z".parse()?;
        let identity = AgentIdentityRecord::new(
            agent_id,
            AgentKind::Named,
            AgentVisibility::Public,
            AgentOwnership::SelfOwned,
            AgentProfilePreset::PublicNamed,
            None,
            None,
        );
        let tx = connection.transaction()?;
        crate::agent_registry::upsert_agent_identity_tx(&tx, &identity, super::name_key)?;
        upsert_agent_state_at_tx(
            &tx,
            &AgentState::new(agent_id),
            base,
            |_| Ok(()),
            |_| Ok(()),
        )?;
        for idx in 0..completed_count {
            let at = base + chrono::Duration::seconds(idx as i64);
            let mut item = WorkItemRecord::new(
                agent_id,
                format!("completed-{idx:05}"),
                WorkItemState::Completed,
            );
            item.id = format!("{agent_id}-completed-{idx:05}");
            item.created_at = at;
            item.updated_at = at;
            insert_new_work_item_tx(&tx, &item)?;
        }
        let mut open = WorkItemRecord::new(agent_id, "open-live", WorkItemState::Open);
        open.id = format!("{agent_id}-open");
        open.created_at = base + chrono::Duration::seconds(completed_count as i64 + 1);
        open.updated_at = open.created_at;
        insert_new_work_item_tx(&tx, &open)?;
        tx.commit()?;
        Ok(())
    }

    fn measure_vm_ops_and_ids(
        connection: &mut rusqlite::Connection,
        agent_id: &str,
        status: RecordListStatus,
        limit: usize,
    ) -> Result<(u64, Vec<String>)> {
        let ops = Arc::new(AtomicU64::new(0));
        let counter = Arc::clone(&ops);
        connection.progress_handler(
            1,
            Some(move || {
                counter.fetch_add(1, Ordering::Relaxed);
                false
            }),
        );
        let result =
            read_work_queue_snapshot_filtered(connection, agent_id, Some(1), || {}, status, limit);
        connection.progress_handler(0, None::<fn() -> bool>);
        let (_, row) = result?.expect("seeded agent exists");
        let facts = row.facts.map_err(anyhow::Error::msg)?;
        let ids = facts
            .non_open_work_items
            .into_iter()
            .map(|item| item.id)
            .collect();
        Ok((ops.load(Ordering::Relaxed), ids))
    }

    let mut small_conn = registry_connection()?;
    seed_agent_history(&mut small_conn, "small-agent", 32)?;

    let mut large_conn = registry_connection()?;
    seed_agent_history(&mut large_conn, "large-agent", 1_000)?;
    seed_agent_history(&mut large_conn, "peer-agent", 8)?;

    let (small_ops, small_ids) =
        measure_vm_ops_and_ids(&mut small_conn, "small-agent", RecordListStatus::All, 10)?;
    let (large_ops, large_ids) =
        measure_vm_ops_and_ids(&mut large_conn, "large-agent", RecordListStatus::All, 10)?;

    assert_eq!(small_ids.len(), 10);
    assert_eq!(large_ids.len(), 10);
    assert_eq!(large_ids[0], "large-agent-completed-00999");
    assert_eq!(large_ids[9], "large-agent-completed-00990");

    // Verify exact parity with the multi-agent `ROW_NUMBER()` batch query.
    let batch_rows = collect_agent_list_posture_rows_filtered(
        &large_conn,
        &["large-agent".to_owned(), "peer-agent".to_owned()],
        RecordListStatus::All,
        10,
    )?;
    let batch_large_ids: Vec<String> = batch_rows.rows[0]
        .facts
        .as_ref()
        .unwrap()
        .non_open_work_items
        .iter()
        .map(|item| item.id.clone())
        .collect();
    assert_eq!(large_ids, batch_large_ids);

    // Deterministic O(window) check: 31x larger completed history (1,000 vs 32)
    // must not scan the full history via a window coroutine (< 2x VM steps,
    // whereas the old `ROW_NUMBER()` scan grew > 20x to ~40,000+ VM steps).
    assert!(
        large_ops < small_ops * 2,
        "single-agent snapshot read scaled with full completed history: small_ops={small_ops}, large_ops={large_ops}"
    );
    Ok(())
}
