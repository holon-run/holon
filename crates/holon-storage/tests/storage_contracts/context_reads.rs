use anyhow::Result;
use chrono::{TimeDelta, TimeZone, Utc};
use holon_domain::{
    execution_types::WorkspaceProjectionKind, DeliverySummaryRecord, ExecutionRootEntry,
    WorkspaceEntry,
};
use holon_storage::{
    conversation::{context_assigned_turn_tx, RevisionWrites},
    evidence::{
        context_completion_delivery_summaries_tx, upsert_execution_root_entry_tx,
        upsert_workspace_entry_tx, EvidenceWrites,
    },
    migrations::migrate,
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
    let mut admitted_ids = Vec::new();
    let selected = context_completion_delivery_summaries_tx(
        &tx,
        "agent-a",
        ["absent", "selected"].into_iter(),
        |payload| {
            admitted_ids.push(serde_json::from_str::<DeliverySummaryRecord>(payload)?.id);
            Ok(())
        },
    )?;
    assert_eq!(admitted_ids, ["newest-empty", "tie-z"]);
    assert_eq!(selected.len(), 1);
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
