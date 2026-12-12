use anyhow::Result;
use chrono::{TimeDelta, TimeZone, Utc};
use holon_domain::{
    execution_types::WorkspaceProjectionKind, DeliverySummaryRecord, ExecutionRootEntry,
    RecordListStatus, TaskKind, TaskRecord, TaskStatus, WakeSource, WorkItemContinuationFrame,
    WorkItemRecord, WorkItemState, WorkspaceEntry,
};
use holon_storage::{
    conversation::{context_assigned_turn_tx, RevisionWrites},
    evidence::{
        context_completion_delivery_summaries_tx, upsert_execution_root_entry_tx,
        upsert_workspace_entry_tx, EvidenceWrites,
    },
    migrations::migrate,
    task::{query_tasks_for_agent, upsert_task_tx},
    wait::context_active_waits_on,
    work_item::{
        self, context_active_continuations_on, context_non_open_work_items_on,
        context_open_work_items_on,
    },
    workspace_context::{active_execution_roots_on, workspace_entries_on, WorkspaceContext},
};
use rusqlite::{params, Connection};

fn migrated_connection() -> Result<Connection> {
    let mut connection = Connection::open_in_memory()?;
    migrate(&mut connection, |_, _| Ok(()))?;
    Ok(connection)
}

#[test]
fn completion_delivery_selects_latest_nonempty_body_in_scope() -> Result<()> {
    let mut connection = migrated_connection()?;
    let tx = connection.transaction()?;
    let writes = EvidenceWrites::new(RevisionWrites::new(|_| Ok(())));
    let start = Utc.timestamp_opt(1_700_000_000, 0).unwrap();
    for (agent, work, id, text, offset) in [
        ("agent-a", "selected", "tie-a", "lower tie", 20),
        ("agent-a", "selected", "tie-z", "canonical winner", 20),
        ("agent-a", "selected", "newest-empty", "", 30),
        ("agent-b", "selected", "foreign", "foreign", 40),
        ("agent-a", "other", "unselected", "unselected", 50),
    ] {
        let mut record = DeliverySummaryRecord::new(agent, work, text, None, None);
        record.id = id.into();
        record.created_at = start + TimeDelta::seconds(offset);
        writes.insert_delivery_summary_evidence_tx(&tx, &record)?;
    }

    // The Work index isolates unrelated bodies before JSON parsing.
    tx.execute(
        "UPDATE delivery_summaries SET payload_json='not-json' WHERE evidence_id='unselected'",
        [],
    )?;
    let selected = context_completion_delivery_summaries_tx(
        &tx,
        "agent-a",
        ["absent", "selected"].into_iter(),
    )?;
    assert_eq!(selected.len(), 1);
    assert_eq!(selected[0].id, "tie-z");
    assert_eq!(selected[0].text, "canonical winner");
    Ok(())
}

#[test]
fn assignment_observation_distinguishes_absence_and_scope_mismatch() -> Result<()> {
    let mut connection = migrated_connection()?;
    let tx = connection.transaction()?;
    assert!(context_assigned_turn_tx(&tx, "agent-a", "message")?.is_none());
    tx.execute(
        "INSERT INTO conversation_input_assignments
            (message_id,agent_id,turn_id,revision,assigned_at)
         VALUES ('message','agent-b','turn',1,'2026-01-01T00:00:00Z')",
        [],
    )?;
    assert_eq!(
        context_assigned_turn_tx(&tx, "agent-b", "message")?.as_deref(),
        Some("turn")
    );
    assert_eq!(
        context_assigned_turn_tx(&tx, "agent-a", "message")
            .unwrap_err()
            .to_string(),
        "context input agent scope mismatch"
    );
    tx.execute("UPDATE conversation_input_assignments SET turn_id=' '", [])?;
    assert_eq!(
        context_assigned_turn_tx(&tx, "agent-b", "message")
            .unwrap_err()
            .to_string(),
        "context assignment Turn ID is empty"
    );
    Ok(())
}

#[test]
fn workspace_reads_order_active_rows_and_isolate_projection_errors() -> Result<()> {
    let mut connection = migrated_connection()?;
    let tx = connection.transaction()?;
    let directory = tempfile::tempdir()?;
    let start = Utc.timestamp_opt(1_700_000_000, 0).unwrap();
    for (workspace, offset) in [("workspace-b", 1), ("workspace-a", 0)] {
        let mut entry = WorkspaceEntry::new(workspace, directory.path().join(workspace), None);
        entry.created_at = start + TimeDelta::seconds(offset);
        entry.updated_at = entry.created_at;
        upsert_workspace_entry_tx(&tx, &entry)?;
    }
    for (id, offset, removed_at) in [
        ("later-root", 2, None),
        ("earlier-root", 1, None),
        ("removed-root", 0, Some(start + TimeDelta::seconds(3))),
    ] {
        upsert_execution_root_entry_tx(
            &tx,
            &ExecutionRootEntry {
                execution_root_id: id.into(),
                workspace_id: "workspace-b".into(),
                filesystem_path: directory.path().join(id),
                root_kind: WorkspaceProjectionKind::CanonicalRoot,
                worktree: None,
                created_at: start + TimeDelta::seconds(offset),
                removed_at,
            },
        )?;
    }
    assert_eq!(
        workspace_entries_on(&tx)?
            .into_iter()
            .map(|entry| entry.workspace_id)
            .collect::<Vec<_>>(),
        ["workspace-a", "workspace-b"]
    );
    assert_eq!(
        active_execution_roots_on(&tx, "workspace-b")?
            .into_iter()
            .map(|root| root.execution_root_id)
            .collect::<Vec<_>>(),
        ["earlier-root", "later-root"]
    );
    tx.execute(
        "UPDATE workspace_entries SET payload_json='invalid' WHERE workspace_id='workspace-a'",
        [],
    )?;
    let workspace = WorkspaceContext::load(&tx)?;
    assert_eq!(
        workspace.entry("workspace-b")?.unwrap().workspace_id,
        "workspace-b"
    );
    assert!(workspace.entry("workspace-a").is_err());
    assert!(workspace.entry("missing")?.is_none());
    tx.execute(
        "UPDATE workspace_entries SET payload_json=json_set(payload_json,'$.workspace_id','foreign')
         WHERE workspace_id=?1",
        ["workspace-b"],
    )?;
    tx.execute(
        "UPDATE execution_root_entries SET payload_json=json_set(payload_json,'$.workspace_id','foreign')
         WHERE execution_root_id=?1",
        params!["earlier-root"],
    )?;
    let workspace = WorkspaceContext::load(&tx)?;
    assert_eq!(
        workspace.entry("workspace-b").unwrap_err().to_string(),
        "context workspace projection mismatch"
    );
    assert_eq!(
        workspace.roots("workspace-b").unwrap_err().to_string(),
        "context execution root workspace projection mismatch"
    );
    Ok(())
}

#[test]
fn work_item_listing_is_partitioned_by_agent() -> Result<()> {
    let mut connection = migrated_connection()?;
    let tx = connection.transaction()?;
    let at = Utc.timestamp_opt(1_700_000_000, 0).unwrap();
    for (agent, id, state, offset) in [
        ("a", "open", WorkItemState::Open, 3),
        ("b", "foreign", WorkItemState::Open, 4),
        ("b", "foreign-done", WorkItemState::Completed, 4),
        ("a", "done-z", WorkItemState::Completed, 2),
        ("a", "done-a", WorkItemState::Completing, 2),
        ("a", "older", WorkItemState::Completed, 1),
    ] {
        let mut item = WorkItemRecord::new(agent, id, state);
        item.id = id.into();
        item.created_at = at;
        item.updated_at = at + TimeDelta::seconds(offset);
        work_item::insert_new_work_item_tx(&tx, &item)?;
    }
    let ids =
        |items: Vec<WorkItemRecord>| items.into_iter().map(|item| item.id).collect::<Vec<_>>();
    assert_eq!(
        ids(work_item::latest_work_items_on(&tx, "a", 20)?),
        ["open", "done-a", "done-z", "older"]
    );
    assert_eq!(ids(context_open_work_items_on(&tx, "a")?), ["open"]);
    assert_eq!(
        ids(context_non_open_work_items_on(&tx, "a", 2)?),
        ["done-a", "done-z"]
    );
    assert!(context_non_open_work_items_on(&tx, "a", 0)?.is_empty());
    let mut batch = Vec::new();
    work_item::append_work_items_by_ids_on(&tx, &["open", "missing"], &mut batch)?;
    work_item::append_work_items_by_ids_on(&tx, &["foreign"], &mut batch)?;
    assert_eq!(ids(batch), ["open", "foreign"]);
    Ok(())
}

#[test]
fn task_active_listing_is_partitioned_by_agent_and_excludes_terminal() -> Result<()> {
    let mut connection = migrated_connection()?;
    let tx = connection.transaction()?;
    let at = Utc.timestamp_opt(1_700_000_000, 0).unwrap();
    for (id, agent, status, offset) in [
        ("running", "a", TaskStatus::Running, 1),
        ("queued", "a", TaskStatus::Queued, 1),
        ("cancelling", "a", TaskStatus::Cancelling, 2),
        ("completed", "a", TaskStatus::Completed, 3),
        ("foreign", "b", TaskStatus::Running, 4),
    ] {
        upsert_task_tx(
            &tx,
            &TaskRecord {
                id: id.into(),
                agent_id: agent.into(),
                kind: TaskKind::CommandTask,
                status,
                created_at: at,
                updated_at: at + TimeDelta::seconds(offset),
                parent_message_id: None,
                work_item_id: None,
                summary: None,
                detail: None,
                recovery: None,
            },
        )?;
    }
    let ids = |status, limit| -> Result<Vec<String>> {
        Ok(query_tasks_for_agent(&tx, "a", status, limit)?
            .into_iter()
            .map(|task| task.id)
            .collect())
    };
    assert_eq!(
        ids(RecordListStatus::Active, usize::MAX)?,
        ["cancelling", "queued", "running"]
    );
    assert_eq!(ids(RecordListStatus::Active, 1)?, ["cancelling"]);
    assert_eq!(ids(RecordListStatus::Terminal, 1)?, ["completed"]);
    assert_eq!(
        ids(RecordListStatus::All, 20)?,
        ["completed", "cancelling", "queued", "running"]
    );
    assert!(ids(RecordListStatus::All, 0)?.is_empty());
    Ok(())
}

#[test]
fn active_waits_read_projected_columns_and_report_only_in_scope_corruption() -> Result<()> {
    let connection = migrated_connection()?;
    for (agent, id, status, sources) in [
        ("a", "z", "active", "[]"),
        ("a", "a", "active", r#"[{"kind":"operator_input"}]"#),
        ("a", "resolved", "resolved", "not-json"),
        ("b", "foreign", "active", "not-json"),
    ] {
        connection.execute(
            "INSERT INTO wait_conditions
             (wait_condition_id, agent_id, work_item_id, status, kind, waiting_for,
              created_at, updated_at, wake_sources_json, continuation_json, payload_json)
             VALUES (?1, ?2, ?1, ?3, 'operator', 'input', '2026-01-01T00:00:00Z',
                     '2026-01-02T00:00:00Z', ?4, '{\"step\":1}', '{}')",
            params![id, agent, status, sources],
        )?;
    }
    let waits = context_active_waits_on(&connection, "a")?;
    assert_eq!(
        waits
            .iter()
            .map(|wait| wait.id.as_str())
            .collect::<Vec<_>>(),
        ["a", "z"]
    );
    assert_eq!(waits[0].wake_sources, [WakeSource::OperatorInput]);
    assert_eq!(waits[0].continuation, Some(serde_json::json!({"step":1})));
    let error = context_active_waits_on(&connection, "b")
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("reading wait conditions") && error.contains("parsing wake_sources_json"),
        "{error}"
    );
    Ok(())
}

#[test]
fn active_continuations_filter_before_decoding_and_break_ties_by_id() -> Result<()> {
    let connection = migrated_connection()?;
    for (agent, id, state) in [
        ("a", "z", "active"),
        ("a", "a", "active"),
        ("b", "foreign", "active"),
        ("a", "old", "resumed"),
    ] {
        let mut frame =
            WorkItemContinuationFrame::new_on_completed(agent, "paused", "current", None);
        frame.id = id.into();
        let payload = if agent == "a" && state == "active" {
            serde_json::to_string(&frame)?
        } else {
            "not-json".into()
        };
        connection.execute(
            "INSERT INTO work_item_continuations
             (continuation_id, agent_id, suspended_work_item_id, active_work_item_id,
              return_policy, state, created_at, updated_at, payload_json)
             VALUES (?1, ?2, 'paused', 'current', 'on_completed', ?3,
                     '2026-01-01T00:00:00Z', '2026-01-02T00:00:00Z', ?4)",
            params![id, agent, state, payload],
        )?;
    }
    let active = context_active_continuations_on(&connection, "a")?;
    assert_eq!(
        active
            .iter()
            .map(|frame| frame.id.as_str())
            .collect::<Vec<_>>(),
        ["a", "z"]
    );
    assert!(context_active_continuations_on(&connection, "b").is_err());
    // Agent posture reads distinct suspended IDs without decoding frame bodies.
    for agent in ["a", "b"] {
        assert_eq!(
            work_item::suspended_work_item_ids_on(&connection, agent)?,
            ["paused"]
        );
    }
    Ok(())
}
