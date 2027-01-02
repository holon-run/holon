use super::*;
use crate::runtime_db::RuntimeDb;
use crate::system::{WorkspaceAccessMode, WorkspaceProjectionKind};
use crate::types::{
    ActiveWorkspaceEntry, AgentStatus, Priority, ProjectionRecoveryPause, QueueEntryRecord,
    QueueEntryStatus, WorkspaceOccupancyRecord, WorktreeSession,
};
use std::path::{Path, PathBuf};

fn fixture() -> Result<(tempfile::TempDir, RuntimeDb)> {
    let dir = tempfile::tempdir()?;
    let db = RuntimeDb::open_and_migrate(
        &dir.path().join("runtime.db"),
        &dir.path().join("runtime.db.lock"),
    )?;
    Ok((dir, db))
}

fn worktree_state(agent_id: &str, root: &Path) -> AgentState {
    let mut state = AgentState::new(agent_id);
    state.status = AgentStatus::AwakeIdle;
    state.active_workspace_entry = Some(ActiveWorkspaceEntry {
        workspace_id: "ws-1".into(),
        workspace_anchor: PathBuf::from("/tmp/holon-ws-anchor"),
        execution_root_id: format!("git_worktree_root:ws-1:{}", root.display()),
        execution_root: root.to_path_buf(),
        projection_kind: WorkspaceProjectionKind::GitWorktreeRoot,
        access_mode: WorkspaceAccessMode::ExclusiveWrite,
        cwd: root.to_path_buf(),
        occupancy_id: Some("occupancy-own".into()),
        projection_metadata: None,
    });
    state.worktree_session = Some(WorktreeSession {
        original_cwd: root.to_path_buf(),
        original_branch: "main".into(),
        worktree_path: root.to_path_buf(),
        worktree_branch: "issue-5080".into(),
    });
    state
}

fn occupancy(occupancy_id: &str, holder: &str, root_id: &str) -> WorkspaceOccupancyRecord {
    WorkspaceOccupancyRecord {
        occupancy_id: occupancy_id.into(),
        execution_root_id: root_id.into(),
        workspace_id: "ws-1".into(),
        holder_agent_id: holder.into(),
        access_mode: WorkspaceAccessMode::ExclusiveWrite,
        acquired_at: Utc::now(),
        released_at: None,
    }
}

fn recovery_command(
    db: &RuntimeDb,
    data_dir: &Path,
    expected: AgentState,
) -> Result<ProjectionRecoveryCommand> {
    let old = expected.active_workspace_entry.as_ref().unwrap();
    let old_execution_root_id = old.execution_root_id.clone();
    db.execution_root_entries()
        .upsert(&crate::types::ExecutionRootEntry {
            execution_root_id: old.execution_root_id.clone(),
            workspace_id: old.workspace_id.clone(),
            filesystem_path: old.execution_root.clone(),
            root_kind: old.projection_kind,
            worktree: None,
            created_at: Utc::now(),
            removed_at: None,
        })?;
    Ok(ProjectionRecoveryCommand {
        agent_id: expected.id.clone(),
        expected_incarnation: None,
        expected_agent_state: Box::new(expected),
        old_execution_root_id,
        data_dir: data_dir.to_path_buf(),
        unavailable_reason: Some("directory_missing".into()),
        audit_event: AuditEvent::legacy(
            "projection_recovered_to_agent_home",
            serde_json::json!({}),
        ),
    })
}

fn read_state(db: &RuntimeDb, agent_id: &str) -> AgentState {
    db.with_read(|connection| {
        let payload: String = connection.query_row(
            "SELECT payload_json FROM agent_states WHERE agent_id = ?1",
            [agent_id],
            |row| row.get(0),
        )?;
        let mut state: AgentState = serde_json::from_str(&payload)?;
        state.pending = super::super::current_query::pending_queue_count(connection, agent_id)?;
        Ok(state)
    })
    .expect("agent state row")
}

fn released(db: &RuntimeDb, occupancy_id: &str) -> Option<String> {
    db.with_read(|connection| {
        Ok(connection
            .query_row(
                "SELECT released_at FROM workspace_occupancies WHERE occupancy_id = ?1",
                [occupancy_id],
                |row| row.get(0),
            )
            .optional()?)
    })
    .expect("occupancy read")
    .flatten()
}

#[test]
fn commit_releases_own_occupancy_without_pausing() -> Result<()> {
    let (dir, db) = fixture()?;
    // The registered path never exists, so the commit's absence recheck holds.
    let root = dir.path().join("missing-root");
    let state = worktree_state("agent-a", &root);
    let root_id = &state
        .active_workspace_entry
        .as_ref()
        .unwrap()
        .execution_root_id;
    db.transaction(|tx| upsert_agent_state_tx(tx, &state).map(|_| ()))?;

    db.workspace_occupancies()
        .upsert(&occupancy("occupancy-own", "agent-a", root_id))?;
    db.workspace_occupancies()
        .upsert(&occupancy("occupancy-foreign", "agent-b", root_id))?;
    db.workspace_occupancies()
        .upsert(&WorkspaceOccupancyRecord {
            released_at: Some(Utc::now()),
            ..occupancy("occupancy-released", "agent-a", root_id)
        })?;

    db.commit_projection_recovery(&recovery_command(&db, dir.path(), state.clone())?)?;
    let stored = read_state(&db, "agent-a");
    assert!(stored.projection_recovery_pause.is_none());
    assert_eq!(
        stored
            .projection_recovery_notice
            .as_ref()
            .unwrap()
            .old_execution_root,
        root
    );
    assert!(stored.worktree_session.is_none());
    // #5844 cutover: projection_recovery stops mutating legacy workspace_occupancies
    // rows; pre-existing rows remain untouched.
    assert!(released(&db, "occupancy-own").is_none());
    assert!(released(&db, "occupancy-foreign").is_none());
    let already = released(&db, "occupancy-released").expect("prior release preserved");
    assert!(!already.is_empty());
    let events = db.audit_events().recent(Some("agent-a"), 10)?;
    assert!(events
        .iter()
        .any(|event| event.kind == "projection_recovered_to_agent_home"));
    Ok(())
}

#[test]
fn existing_pause_confirmation_preserves_queued_project_work() -> Result<()> {
    let (dir, db) = fixture()?;
    let home = dir.path().join("home");
    std::fs::create_dir(&home)?;
    let mut state = worktree_state("agent-a", &dir.path().join("missing-root"));
    let now = Utc::now();
    let queued = QueueEntryRecord {
        message_id: "queued-project-message".into(),
        agent_id: state.id.clone(),
        priority: Priority::Normal,
        status: QueueEntryStatus::Queued,
        created_at: now,
        updated_at: now,
    };
    db.queue_entries().upsert(&queued)?;
    state.pending = 1;
    let active = state.active_workspace_entry.as_ref().unwrap();
    let old_root = active.execution_root_id.clone();
    // A pre-upgrade pause is independent of the new fallback.
    state.active_workspace_entry = Some(crate::runtime::workspace_recovery::checked_agent_home(
        &home, &state.id,
    )?);
    state.worktree_session = None;
    state.projection_recovery_pause = Some(ProjectionRecoveryPause {
        old_workspace_id: "ws-1".into(),
        old_execution_root_id: old_root.clone(),
        reason: "workspace_projection_missing".into(),
        paused_at: now,
        agent_home_confirmed_at: None,
    });
    db.transaction(|tx| {
        tx.execute(
            "INSERT INTO agent_identities
                 (agent_id, kind, visibility, status, created_at, updated_at, payload_json)
                 VALUES ('agent-a', 'named', 'public', 'active',
                         '2026-12-10T00:00:00Z', '2026-12-10T00:00:00Z', '{}')",
            [],
        )?;
        upsert_agent_state_tx(tx, &state)?;
        Ok(())
    })?;
    let recovered = read_state(&db, "agent-a");
    assert_eq!(recovered.pending, 1);
    let pause = recovered.projection_recovery_pause.as_ref().unwrap();
    assert!(pause.agent_home_confirmed_at.is_none());
    assert!(db
        .confirm_projection_recovery(&recovered, 2, &home, "user:op")
        .is_err());
    assert_eq!(
        db.confirm_projection_recovery(&recovered, 1, &home, "user:op")?
            .0,
        "agent_home_confirmed"
    );
    let confirmed = read_state(&db, "agent-a");
    assert_eq!(confirmed.pending, 1);
    assert_eq!(db.queue_entries().latest(&queued.message_id)?, Some(queued));
    let retained = confirmed.projection_recovery_pause.as_ref().unwrap();
    assert_eq!(retained.old_execution_root_id, old_root);
    assert_eq!(retained.reason, pause.reason);
    assert!(retained.agent_home_confirmed_at.is_some());
    assert_eq!(
        confirmed.active_workspace_entry,
        recovered.active_workspace_entry
    );
    assert_eq!(
        db.confirm_projection_recovery(&confirmed, 1, &home, "user:op")?
            .0,
        "agent_home_already_confirmed"
    );
    let events = db.audit_events().recent(Some("agent-a"), 10)?;
    let confirmations: Vec<_> = events
        .iter()
        .filter(|event| event.kind == "projection_recovery_agent_home_confirmed")
        .collect();
    assert_eq!(confirmations.len(), 1);
    assert_eq!(confirmations[0].data["operator"], "user:op");
    assert_eq!(confirmations[0].data["original_pause_reason"], pause.reason);
    assert_eq!(
        confirmations[0].data["released_occupancy_ids"],
        serde_json::json!([])
    );
    Ok(())
}

#[test]
fn commit_rejects_stale_expected_state() -> Result<()> {
    let (dir, db) = fixture()?;
    let root = dir.path().join("missing-root");
    let state = worktree_state("agent-b", &root);
    db.transaction(|tx| upsert_agent_state_tx(tx, &state).map(|_| ()))?;
    let command = recovery_command(&db, dir.path(), state)?;
    db.commit_projection_recovery(&command)?;
    assert!(db.commit_projection_recovery(&command).is_err());
    let stored = read_state(&db, "agent-b");
    assert!(stored.projection_recovery_notice.is_some());
    Ok(())
}

#[test]
fn commit_refuses_reappeared_root() -> Result<()> {
    let (dir, db) = fixture()?;
    // A present root directory blocks the recovery transaction.
    let root = dir.path().join("present-root");
    std::fs::create_dir_all(&root)?;
    let state = worktree_state("agent-c", &root);
    db.transaction(|tx| upsert_agent_state_tx(tx, &state).map(|_| ()))?;
    let result = db.commit_projection_recovery(&recovery_command(&db, dir.path(), state.clone())?);
    assert!(result
        .unwrap_err()
        .to_string()
        .contains("no longer confirmed absent"));
    assert_eq!(read_state(&db, "agent-c"), state);
    Ok(())
}

#[test]
fn commit_rechecks_home_and_occupancy_after_preflight() -> Result<()> {
    let (dir, db) = fixture()?;
    let home = dir.path().join("home");
    let state = worktree_state("agent-a", &dir.path().join("gone"));
    db.transaction(|tx| upsert_agent_state_tx(tx, &state).map(|_| ()))?;
    let before = recovery_command(&db, &home, state.clone())?;
    assert!(db
        .commit_projection_recovery(&before)
        .unwrap_err()
        .to_string()
        .contains("AgentHome is not readable"));
    assert_eq!(read_state(&db, &state.id), state);

    std::fs::create_dir(&home)?;
    // #5844 cutover: legacy workspace_occupancies rows no longer gate or get
    // mutated by projection recovery.
    db.workspace_occupancies().upsert(&occupancy(
        "new-occupancy",
        &state.id,
        &before.old_execution_root_id,
    ))?;
    db.commit_projection_recovery(&before)?;
    assert!(read_state(&db, &state.id)
        .projection_recovery_notice
        .is_some());
    assert!(released(&db, "new-occupancy").is_none());
    Ok(())
}

#[test]
fn commit_refuses_in_flight_business_without_touching_state_or_occupancy() -> Result<()> {
    let (dir, db) = fixture()?;
    let state = worktree_state("agent-busy", &dir.path().join("missing-root"));
    let root_id = &state
        .active_workspace_entry
        .as_ref()
        .unwrap()
        .execution_root_id;
    db.transaction(|tx| upsert_agent_state_tx(tx, &state).map(|_| ()))?;
    db.workspace_occupancies()
        .upsert(&occupancy("occupancy-own", &state.id, root_id))?;
    let now = Utc::now();
    let queue_entry = QueueEntryRecord {
        message_id: "claimed-message".into(),
        agent_id: state.id.clone(),
        priority: Priority::Normal,
        status: QueueEntryStatus::Dequeued,
        created_at: now,
        updated_at: now,
    };
    db.queue_entries().upsert(&queue_entry)?;
    let error = db
        .commit_projection_recovery(&recovery_command(&db, dir.path(), state.clone())?)
        .expect_err("unresolved current claim blocks recovery");
    assert_eq!(error.to_string(), "in_flight_business");
    assert_eq!(read_state(&db, &state.id), state);
    assert!(released(&db, "occupancy-own").is_none());
    assert_eq!(
        db.queue_entries().latest(&queue_entry.message_id)?,
        Some(queue_entry)
    );
    Ok(())
}

#[test]
fn commit_recovers_without_occupancy_rows_and_refuses_symlink_ancestor() -> Result<()> {
    let (dir, db) = fixture()?;
    let root = dir.path().join("missing-without-occupancy");
    let mut state = worktree_state("agent-no-occ", &root);
    state.active_workspace_entry.as_mut().unwrap().occupancy_id = None;
    db.transaction(|tx| upsert_agent_state_tx(tx, &state).map(|_| ()))?;
    assert!(db.workspace_occupancies().latest_all()?.is_empty());

    let cmd = recovery_command(&db, dir.path(), state.clone())?;
    db.commit_projection_recovery(&cmd)?;

    let stored = read_state(&db, "agent-no-occ");
    assert!(stored.projection_recovery_notice.is_some());
    assert!(
        db.workspace_occupancies().latest_all()?.is_empty(),
        "projection recovery must not reconstruct or insert workspace_occupancies rows"
    );

    #[cfg(unix)]
    {
        let real_parent = dir.path().join("real-parent");
        std::fs::create_dir(&real_parent)?;
        let link_parent = dir.path().join("link-parent");
        std::os::unix::fs::symlink(&real_parent, &link_parent)?;
        let symlinked_root = link_parent.join("missing-leaf");
        let mut sym_state = worktree_state("agent-sym", &symlinked_root);
        sym_state
            .active_workspace_entry
            .as_mut()
            .unwrap()
            .occupancy_id = None;
        db.transaction(|tx| upsert_agent_state_tx(tx, &sym_state).map(|_| ()))?;
        let sym_cmd = recovery_command(&db, dir.path(), sym_state.clone())?;
        let err = db
            .commit_projection_recovery(&sym_cmd)
            .expect_err("symlinked ancestor must not be treated as confirmed absence");
        assert!(err.to_string().contains("no longer confirmed absent"));
        assert_eq!(read_state(&db, "agent-sym"), sym_state);
    }
    Ok(())
}

#[test]
fn commit_projection_recovery_rejects_deleted_deleting_and_stale_incarnation() -> Result<()> {
    use crate::types::{
        AgentIdentityRecord, AgentKind, AgentOwnership, AgentProfilePreset, AgentRegistryStatus,
        AgentVisibility,
    };

    for status in [AgentRegistryStatus::Deleting, AgentRegistryStatus::Deleted] {
        let (dir, db) = fixture()?;
        let agent_id = "fenced-recovery-agent";
        let root = dir.path().join("missing-root");
        let mut state = worktree_state(agent_id, &root);
        state.active_workspace_entry.as_mut().unwrap().occupancy_id = None;
        db.agent_states().upsert_for_fixture(&state)?;

        let mut identity = AgentIdentityRecord::new(
            agent_id,
            AgentKind::Named,
            AgentVisibility::Public,
            AgentOwnership::SelfOwned,
            AgentProfilePreset::PublicNamed,
            None,
            None,
        );
        identity.incarnation = 2;
        identity.status = status;
        db.agent_identities().upsert(&identity)?;

        let mut cmd = recovery_command(&db, dir.path(), state.clone())?;
        cmd.expected_incarnation = Some(2);
        let err = db
            .commit_projection_recovery(&cmd)
            .expect_err("non-active identity must block projection recovery");
        assert!(
            err.to_string().contains("no longer active"),
            "status={status:?} err={err:#}"
        );
        assert_eq!(read_state(&db, agent_id), state);
    }
    Ok(())
}
