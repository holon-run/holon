use serde_json::json;

use super::*;
use crate::{
    runtime_db::temp_fixture::TempRuntimeDb,
    system::{WorkspaceAccessMode, WorkspaceProjectionKind},
    types::{
        AgentIdentityRecord, AgentKind, AgentOwnership, AgentProfilePreset, AgentState,
        AgentVisibility,
    },
};

fn binding() -> TaskWorktreeSettlementBinding {
    TaskWorktreeSettlementBinding {
        parent_id: "parent".into(),
        parent_incarnation: 4,
        task_id: "task".into(),
        child_id: "child".into(),
        child_incarnation: 7,
        execution_root_id: "git-worktree-root".into(),
        nonce: Uuid::new_v4(),
    }
}

fn seed_handoff(
    db: &RuntimeDb,
    binding: &TaskWorktreeSettlementBinding,
    incarnation: u64,
) -> Result<(ActiveWorkspaceEntry, WorkspaceOccupancyRecord)> {
    let mut child = AgentIdentityRecord::new(
        &binding.child_id,
        AgentKind::Child,
        AgentVisibility::Private,
        AgentOwnership::ParentSupervised,
        AgentProfilePreset::PrivateChild,
        Some(binding.parent_id.clone()),
        Some(binding.task_id.clone()),
    );
    child.incarnation = incarnation;
    db.agent_identities().upsert(&child)?;
    let projection = ActiveWorkspaceEntry {
        workspace_id: "workspace".into(),
        workspace_anchor: "/workspace".into(),
        execution_root_id: binding.execution_root_id.clone(),
        execution_root: "/task-worktree".into(),
        projection_kind: WorkspaceProjectionKind::GitWorktreeRoot,
        access_mode: WorkspaceAccessMode::ExclusiveWrite,
        cwd: "/task-worktree".into(),
        occupancy_id: Some("child-occupancy".into()),
        projection_metadata: None,
    };
    let occupancy = WorkspaceOccupancyRecord {
        occupancy_id: "child-occupancy".into(),
        execution_root_id: binding.execution_root_id.clone(),
        workspace_id: projection.workspace_id.clone(),
        holder_agent_id: binding.child_id.clone(),
        access_mode: projection.access_mode,
        acquired_at: Utc::now(),
        released_at: None,
    };
    let mut state = AgentState::new(&binding.child_id);
    state.attached_workspaces = vec![projection.workspace_id.clone()];
    state.active_workspace_entry = Some(projection.clone());
    db.agent_states().upsert_for_fixture(&state)?;
    db.workspace_occupancies().upsert(&occupancy)?;
    Ok((projection, occupancy))
}

fn stored_child_projection(
    db: &RuntimeDb,
    binding: &TaskWorktreeSettlementBinding,
) -> Result<(Option<ActiveWorkspaceEntry>, i64)> {
    db.with_read(|conn| {
        let state = projected_agent_state_on(conn, &binding.child_id)?.unwrap();
        let revision = conn.query_row(
            "SELECT control_revision FROM agent_states WHERE agent_id = ?1",
            [&binding.child_id],
            |row| row.get(0),
        )?;
        Ok((state.active_workspace_entry, revision))
    })
}

#[test]
fn handoff_clears_projection_without_requiring_occupancy_and_releases_matching_legacy_row(
) -> Result<()> {
    let fixture = TempRuntimeDb::new()?;
    let db = &fixture.db;
    let binding = binding();
    let (projection, occupancy) = seed_handoff(db, &binding, binding.child_incarnation)?;
    let unrelated = WorkspaceOccupancyRecord {
        occupancy_id: "unrelated".into(),
        execution_root_id: "another-root".into(),
        ..occupancy.clone()
    };
    db.workspace_occupancies().upsert(&unrelated)?;
    let ledger = db.task_worktree_settlements();
    ledger.write_intent(&binding)?;
    let (_, revision) = stored_child_projection(db, &binding)?;

    ledger.detach_child_projection(&binding, Some(&projection), None, |_| Ok(()))?;
    assert_eq!(stored_child_projection(db, &binding)?, (None, revision + 1));
    let records = db.workspace_occupancies().latest_all()?;
    assert!(records.contains(&unrelated));
    let released = records
        .into_iter()
        .find(|record| record.occupancy_id == occupancy.occupancy_id)
        .unwrap();
    assert!(released.released_at.is_some());
    assert_eq!(
        WorkspaceOccupancyRecord {
            released_at: None,
            ..released
        },
        occupancy
    );
    assert_eq!(
        ledger.write_intent(&binding)?,
        TaskWorktreeIntentWrite::ExistingIntent
    );
    assert!(ledger
        .detach_child_projection(&binding, Some(&projection), None, |_| Ok(()))
        .is_err());
    assert_eq!(stored_child_projection(db, &binding)?, (None, revision + 1));
    Ok(())
}

#[test]
fn handoff_succeeds_when_legacy_occupancy_is_absent() -> Result<()> {
    let fixture = TempRuntimeDb::new()?;
    let db = &fixture.db;
    let binding = binding();
    let (mut projection, occupancy) = seed_handoff(db, &binding, binding.child_incarnation)?;
    // Delete all legacy occupancy rows and clear projection.occupancy_id.
    db.transaction(|tx| {
        tx.execute("DELETE FROM workspace_occupancies", [])?;
        Ok(())
    })?;
    projection.occupancy_id = None;
    let mut state = AgentState::new(&binding.child_id);
    state.attached_workspaces = vec![projection.workspace_id.clone()];
    state.active_workspace_entry = Some(projection.clone());
    db.agent_states().upsert_for_fixture(&state)?;

    let ledger = db.task_worktree_settlements();
    ledger.write_intent(&binding)?;
    let (_, revision) = stored_child_projection(db, &binding)?;
    ledger.detach_child_projection(&binding, Some(&projection), None, |_| Ok(()))?;
    assert_eq!(stored_child_projection(db, &binding)?, (None, revision + 1));
    assert!(db.workspace_occupancies().latest_all()?.is_empty());
    let _ = occupancy;
    Ok(())
}

#[test]
fn handoff_conflicts_leave_projection_revision_and_occupancies_unchanged() -> Result<()> {
    for conflict in [
        "intent",
        "nonce",
        "outcome",
        "incarnation",
        "projection",
        "revoked_attachment",
        "competing_reference",
    ] {
        let fixture = TempRuntimeDb::new()?;
        let db = &fixture.db;
        let mut binding = binding();
        let incarnation = binding.child_incarnation + u64::from(conflict == "incarnation");
        let (mut projection, _occupancy) = seed_handoff(db, &binding, incarnation)?;
        let ledger = db.task_worktree_settlements();
        if conflict != "intent" {
            ledger.write_intent(&binding)?;
        }
        match conflict {
            "nonce" => binding.nonce = Uuid::new_v4(),
            "outcome" => ledger.write_outcome(&binding, &json!({"status": "retained"}))?,
            "projection" => projection.cwd = "/task-worktree/other".into(),
            "revoked_attachment" => {
                let mut state = db.agent_states().latest(&binding.child_id)?.unwrap();
                state.attached_workspaces.clear();
                db.agent_states().upsert_for_fixture(&state)?;
            }
            _ => {}
        }
        let before_state = stored_child_projection(db, &binding)?;
        let before_occupancy = db.workspace_occupancies().latest_all()?;
        assert!(
            ledger
                .detach_child_projection(&binding, Some(&projection), None, |_| {
                    if conflict == "competing_reference" {
                        anyhow::bail!("competing real reference");
                    }
                    Ok(())
                })
                .is_err(),
            "handoff accepted {conflict} conflict"
        );
        assert_eq!(stored_child_projection(db, &binding)?, before_state);
        assert_eq!(db.workspace_occupancies().latest_all()?, before_occupancy);
    }
    Ok(())
}

#[test]
fn legacy_session_handoff_rechecks_session_without_relying_on_occupancy() -> Result<()> {
    let fixture = TempRuntimeDb::new()?;
    let db = &fixture.db;
    let binding = binding();
    let (_, occupancy) = seed_handoff(db, &binding, binding.child_incarnation)?;
    let mut child = AgentState::new(&binding.child_id);
    let session = WorktreeSession {
        original_cwd: "/workspace".into(),
        original_branch: "main".into(),
        worktree_path: "/task-worktree".into(),
        worktree_branch: "task-branch".into(),
    };
    child.worktree_session = Some(session.clone());
    db.agent_states().upsert_for_fixture(&child)?;
    let ledger = db.task_worktree_settlements();
    ledger.write_intent(&binding)?;
    let (_, revision) = stored_child_projection(db, &binding)?;

    let stale = WorktreeSession {
        worktree_branch: "other-branch".into(),
        ..session.clone()
    };
    assert!(ledger
        .detach_child_projection(&binding, None, Some(&stale), |_| Ok(()))
        .unwrap_err()
        .to_string()
        .contains("session changed"));
    assert_eq!(stored_child_projection(db, &binding)?, (None, revision));

    // Succeeds even when a stale legacy occupancy row still exists in
    // `workspace_occupancies`, because real-reference checks govern handoff.
    ledger.detach_child_projection(&binding, None, Some(&session), |_| Ok(()))?;
    db.with_read(|conn| {
        let state = projected_agent_state_on(conn, &binding.child_id)?.unwrap();
        assert!(state.worktree_session.is_none());
        Ok(())
    })?;
    assert_eq!(stored_child_projection(db, &binding)?, (None, revision + 1));
    assert_eq!(db.workspace_occupancies().latest_all()?, vec![occupancy]);
    Ok(())
}

#[test]
fn unprojected_handoff_allows_child_switched_to_another_root_and_rejects_same_root() -> Result<()> {
    let fixture = TempRuntimeDb::new()?;
    let db = &fixture.db;
    let binding = binding();
    let (projection, _) = seed_handoff(db, &binding, binding.child_incarnation)?;
    let ledger = db.task_worktree_settlements();
    ledger.write_intent(&binding)?;

    // If the child is still projected onto the target worktree, passing
    // `expected_projection = None` must fail rather than silently skipping detach.
    assert!(ledger
        .detach_child_projection(&binding, None, None, |_| Ok(()))
        .unwrap_err()
        .to_string()
        .contains("child projection changed"));

    // Once the child has moved to a different root (e.g. agent_home after
    // workspace recovery), `expected_projection = None` succeeds without
    // wiping the unrelated projection.
    let mut other_root = projection.clone();
    other_root.workspace_id = "agent_home:child".into();
    other_root.execution_root_id = "canonical_root:agent_home:child".into();
    other_root.execution_root = "/agent-home".into();
    other_root.cwd = "/agent-home".into();
    let mut child = db.agent_states().latest(&binding.child_id)?.unwrap();
    child.active_workspace_entry = Some(other_root.clone());
    db.agent_states().upsert_for_fixture(&child)?;

    let mut verified = false;
    ledger.detach_child_projection(&binding, None, None, |_| {
        verified = true;
        Ok(())
    })?;
    assert!(verified);
    assert_eq!(
        db.agent_states()
            .latest(&binding.child_id)?
            .and_then(|state| state.active_workspace_entry),
        Some(other_root)
    );
    Ok(())
}

#[test]
fn intent_and_outcome_survive_restart_and_both_fence_exact_child() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db_path = dir.path().join("runtime.sqlite");
    let lock_path = dir.path().join("runtime.lock");
    let open = || RuntimeDb::open_and_migrate(db_path.clone(), lock_path.clone());
    let binding = binding();
    let read = |db: &RuntimeDb| {
        db.task_worktree_settlements().find_by_parent_task(
            &binding.parent_id,
            binding.parent_incarnation,
            &binding.task_id,
        )
    };
    let outcome = json!({"status": "retained", "reason": "prior attempt unconfirmed"});

    {
        let db = open()?;
        let ledger = db.task_worktree_settlements();
        assert_eq!(read(&db)?, None);
        assert!(!ledger.has_for_child("child", 7)?);
        assert_eq!(
            ledger.write_intent(&binding)?,
            TaskWorktreeIntentWrite::Inserted
        );
    }
    {
        let db = open()?;
        let ledger = db.task_worktree_settlements();
        assert_eq!(
            read(&db)?,
            Some(TaskWorktreeSettlement {
                binding: binding.clone(),
                outcome: None
            }),
        );
        assert_eq!(
            ledger.write_intent(&binding)?,
            TaskWorktreeIntentWrite::ExistingIntent
        );
        assert!(ledger.has_for_child("child", 7)?);
        assert!(!ledger.has_for_child("child", 8)?);
        assert!(!ledger.has_for_child("other-child", 7)?);
        assert_eq!(ledger.find_by_parent_task("parent", 5, "task")?, None);
        assert_eq!(ledger.find_by_parent_task("other-parent", 4, "task")?, None);
        ledger.write_outcome(&binding, &outcome)?;
    }
    {
        let db = open()?;
        let ledger = db.task_worktree_settlements();
        assert_eq!(
            read(&db)?,
            Some(TaskWorktreeSettlement {
                binding: binding.clone(),
                outcome: Some(outcome.clone())
            }),
        );
        assert_eq!(
            ledger.write_intent(&binding)?,
            TaskWorktreeIntentWrite::ExistingOutcome(outcome),
        );
        assert!(ledger.has_for_child("child", 7)?);
    }
    Ok(())
}

#[test]
fn conflicting_generation_child_and_nonce_cannot_acquire_a_second_intent() -> Result<()> {
    let fixture = TempRuntimeDb::new()?;
    let ledger = fixture.db.task_worktree_settlements();
    let binding = binding();
    ledger.write_intent(&binding)?;
    let mutable_bindings = [
        TaskWorktreeSettlementBinding {
            nonce: Uuid::new_v4(),
            ..binding.clone()
        },
        TaskWorktreeSettlementBinding {
            execution_root_id: "another-root".into(),
            ..binding.clone()
        },
        TaskWorktreeSettlementBinding {
            child_id: "another-child".into(),
            ..binding.clone()
        },
        TaskWorktreeSettlementBinding {
            child_incarnation: 8,
            ..binding.clone()
        },
        TaskWorktreeSettlementBinding {
            task_id: "another-task".into(),
            ..binding.clone()
        },
        // Same child under a different parent key even with a fresh nonce.
        TaskWorktreeSettlementBinding {
            parent_incarnation: 5,
            nonce: Uuid::new_v4(),
            ..binding.clone()
        },
        // Same nonce under a different parent/task and exact child key.
        TaskWorktreeSettlementBinding {
            parent_id: "another-parent".into(),
            child_incarnation: 8,
            ..binding.clone()
        },
    ];
    for conflicting in mutable_bindings {
        assert!(
            ledger.write_intent(&conflicting).is_err(),
            "{conflicting:?}"
        );
    }
    assert_eq!(
        ledger.write_intent(&binding)?,
        TaskWorktreeIntentWrite::ExistingIntent
    );
    assert!(!ledger.has_for_child("child", 8)?);

    // Textual ids may recur in later incarnations; a fresh nonce and exact
    // child generation are independent even if Git reused the root id.
    let successor = TaskWorktreeSettlementBinding {
        parent_incarnation: 5,
        child_incarnation: 8,
        nonce: Uuid::new_v4(),
        ..binding
    };
    assert_eq!(
        ledger.write_intent(&successor)?,
        TaskWorktreeIntentWrite::Inserted
    );
    Ok(())
}

#[test]
fn outcome_requires_exact_intent_and_first_payload_is_immutable() -> Result<()> {
    let fixture = TempRuntimeDb::new()?;
    let ledger = fixture.db.task_worktree_settlements();
    let binding = binding();
    let outcome = json!({"status": "removed", "branch_deleted": false});
    assert!(ledger.write_outcome(&binding, &outcome).is_err());
    assert!(!ledger.has_for_child("child", 7)?);
    ledger.write_intent(&binding)?;
    let conflicting = TaskWorktreeSettlementBinding {
        nonce: Uuid::new_v4(),
        ..binding.clone()
    };
    assert!(ledger.write_outcome(&conflicting, &outcome).is_err());
    assert!(ledger.write_outcome(&binding, &Value::Null).is_err());
    assert_eq!(
        ledger.write_intent(&binding)?,
        TaskWorktreeIntentWrite::ExistingIntent
    );

    ledger.write_outcome(&binding, &outcome)?;
    ledger.write_outcome(
        &binding,
        &json!({"branch_deleted": false, "status": "removed"}),
    )?;
    assert!(ledger
        .write_outcome(&binding, &json!({"status": "retained"}))
        .is_err());
    assert_eq!(
        ledger.write_intent(&binding)?,
        TaskWorktreeIntentWrite::ExistingOutcome(outcome),
    );
    Ok(())
}
