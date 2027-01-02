use std::path::PathBuf;

use anyhow::Result;
use chrono::Utc;
use holon_domain::{
    execution_types::{WorkspaceAccessMode, WorkspaceProjectionKind},
    input_mutation_receipt::{canonical_result_digest, InputMutationFamily, PreparedInputMutation},
    ActiveWorkspaceEntry, AgentIdentityRecord, AgentKind, AgentOwnership, AgentProfilePreset,
    AgentRegistryStatus, AgentState, AgentStatus, AgentVisibility, InputEvidenceScope,
    WorktreeSession,
};
use rusqlite::params;

use crate::agent_state::{upsert_agent_state_at_tx, upsert_agent_state_unchecked_at_tx};
use crate::tests::{migrated_connection, write_identity};

fn sample_worktree_entry() -> ActiveWorkspaceEntry {
    ActiveWorkspaceEntry {
        workspace_id: "ws-1".into(),
        workspace_anchor: PathBuf::from("/tmp/repo"),
        execution_root_id: "git_worktree_root:ws-1:task-1".into(),
        execution_root: PathBuf::from("/tmp/worktrees/task-1"),
        projection_kind: WorkspaceProjectionKind::GitWorktreeRoot,
        access_mode: WorkspaceAccessMode::ExclusiveWrite,
        cwd: PathBuf::from("/tmp/worktrees/task-1"),
        occupancy_id: None,
        projection_metadata: None,
    }
}

fn sample_worktree_session() -> WorktreeSession {
    WorktreeSession {
        original_cwd: PathBuf::from("/tmp/repo"),
        original_branch: "main".into(),
        worktree_path: PathBuf::from("/tmp/worktrees/task-1"),
        worktree_branch: "task-1".into(),
    }
}

#[test]
fn deleted_agent_state_fence_allows_only_pending_task_stop_worktree_detach_or_active_cleanup(
) -> Result<()> {
    let mut conn = migrated_connection()?;
    let now = Utc::now();
    let hex64 = "a".repeat(64);

    let mut child = AgentIdentityRecord::new(
        "subagent-stop-1",
        AgentKind::Child,
        AgentVisibility::Private,
        AgentOwnership::ParentSupervised,
        AgentProfilePreset::PrivateChild,
        Some("default".into()),
        Some("task-1".into()),
    );
    child.incarnation = 2;
    child.status = AgentRegistryStatus::Deleted;
    child.deleted_at = Some(now);

    // 1. Inserting a brand-new `agent_states` row on a `Deleted` tombstone is always fenced.
    {
        let tx = conn.transaction()?;
        write_identity(&tx, &child)?;
        let fresh = AgentState::new(&child.agent_id);
        let err = upsert_agent_state_at_tx(&tx, &fresh, now, |_| Ok(()), |_| Ok(())).unwrap_err();
        assert!(err.to_string().contains("agent_cleanup_fenced"), "{err:#}");
        tx.commit()?;
    }

    // Seed an active-turn pre-abort child state (as left when `TaskStop` aborts and tombstones
    // an executing task-owned child before detaching its worktree projection).
    let mut pre_stop = AgentState::new(&child.agent_id);
    pre_stop.status = AgentStatus::AwakeRunning;
    pre_stop.turn_index = 3;
    pre_stop.current_run_id = Some("run-3".into());
    pre_stop.current_turn_id = Some("turn-3".into());
    pre_stop.attached_workspaces = vec!["ws-1".into()];
    pre_stop.active_workspace_entry = Some(sample_worktree_entry());
    pre_stop.worktree_session = Some(sample_worktree_session());
    {
        let tx = conn.transaction()?;
        upsert_agent_state_unchecked_at_tx(&tx, &pre_stop, now, |_| Ok(()), |_| Ok(()))?;
        tx.commit()?;
    }

    // 2. Without an active `task_stop_effects` (`worktree_state = 'pending'`) row, detaching
    //    `active_workspace_entry` on a `Deleted` child is fenced.
    let mut detached = pre_stop.clone();
    detached.active_workspace_entry = None;
    detached.worktree_session = None;
    {
        let tx = conn.transaction()?;
        let err =
            upsert_agent_state_at_tx(&tx, &detached, now, |_| Ok(()), |_| Ok(())).unwrap_err();
        assert!(err.to_string().contains("agent_cleanup_fenced"), "{err:#}");
    }

    // 3. Seed an in-flight `task_stop_effects` row for a *wrong* incarnation (`1 != 2`): still fenced.
    {
        let tx = conn.transaction()?;
        let prepared = PreparedInputMutation::new(
            InputMutationFamily::Queue,
            "nonce-stop-1".into(),
            vec![InputEvidenceScope {
                agent_id: "default".into(),
                identity_incarnation: 1,
            }],
            hex64.clone(),
            now,
        )?;
        let digest = canonical_result_digest(&prepared, &serde_json::json!({}), now)?;
        crate::input_mutation_receipts::insert_receipt_tx(&tx, &prepared, "{}", now, &digest)?;
        tx.execute(
            "INSERT INTO task_stop_effects
               (command_nonce, agent_id, identity_incarnation, task_id, task_created_at,
                generation_digest, intent_digest, prepared_json, intent_json, ack_task_json,
                ack_task_digest, revision, physical_state, child_state, worktree_state,
                result_state, progress_json, created_at, updated_at)
             VALUES ('nonce-stop-1', 'default', 1, 'task-1', ?1, ?2, ?2, '{}',
                     json_object('child', json_object('scope', json_object('agent_id', ?3, 'identity_incarnation', 1))),
                     '{}', ?2, 1, 'monitor_joined', 'retired_joined', 'pending', 'pending', '{}', ?1, ?1)",
            params![now.to_rfc3339(), hex64, child.agent_id],
        )?;
        let err =
            upsert_agent_state_at_tx(&tx, &detached, now, |_| Ok(()), |_| Ok(())).unwrap_err();
        assert!(err.to_string().contains("agent_cleanup_fenced"), "{err:#}");
        tx.commit()?;
    }

    // 4. Point `task_stop_effects` at the exact `(agent_id, incarnation = 2)` with `worktree_state = 'pending'`:
    //    - non-worktree mutations (e.g. advancing `turn_index` or changing `attached_workspaces`) stay fenced;
    //    - worktree-only detachment (`active_workspace_entry = None`, `worktree_session = None`) succeeds!
    {
        let tx = conn.transaction()?;
        tx.execute(
            "UPDATE task_stop_effects
             SET intent_json = json_object('child', json_object('scope', json_object('agent_id', ?1, 'identity_incarnation', 2)))
             WHERE command_nonce = 'nonce-stop-1'",
            params![child.agent_id],
        )?;
        let mut rogue = detached.clone();
        rogue.turn_index = 4;
        let err = upsert_agent_state_at_tx(&tx, &rogue, now, |_| Ok(()), |_| Ok(())).unwrap_err();
        assert!(err.to_string().contains("agent_cleanup_fenced"), "{err:#}");

        upsert_agent_state_at_tx(&tx, &detached, now, |_| Ok(()), |_| Ok(()))?;
        tx.commit()?;
    }

    // 5. Once `worktree_state` settles (`removed`) or private-history purge starts, further writes are fenced.
    {
        let tx = conn.transaction()?;
        upsert_agent_state_unchecked_at_tx(&tx, &pre_stop, now, |_| Ok(()), |_| Ok(()))?;
        tx.execute(
            "UPDATE task_stop_effects SET worktree_state = 'removed' WHERE command_nonce = 'nonce-stop-1'",
            [],
        )?;
        let err =
            upsert_agent_state_at_tx(&tx, &detached, now, |_| Ok(()), |_| Ok(())).unwrap_err();
        assert!(err.to_string().contains("agent_cleanup_fenced"), "{err:#}");

        tx.execute(
            "UPDATE task_stop_effects SET worktree_state = 'pending' WHERE command_nonce = 'nonce-stop-1'",
            [],
        )?;
        tx.execute(
            "INSERT INTO runtime_metadata (key, value, created_at, updated_at)
             VALUES (?1, json_object('incarnation', 2, 'purge_started', json('true')), ?2, ?2)",
            params![
                format!("agent_deletion_cleanup:{}", child.agent_id),
                now.to_rfc3339()
            ],
        )?;
        let err_purged =
            upsert_agent_state_at_tx(&tx, &detached, now, |_| Ok(()), |_| Ok(())).unwrap_err();
        assert!(
            err_purged
                .to_string()
                .contains("private history cleanup already started"),
            "{err_purged:#}"
        );
    }

    Ok(())
}
