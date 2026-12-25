use super::*;
use crate::runtime::worktree_evidence::prepare_physical_removal;

#[tokio::test]
async fn peer_removes_current_checkout_without_adopting_it() -> Result<()> {
    let (_home, host, creator) = host_backed_test_runtime().await;
    let repo = init_git_repo();
    let workspace = creator
        .attach_workspace_path(repo.path().into())
        .await?
        .workspace;
    host.create_named_agent("cleaner", None).await?;
    let cleaner = host.get_public_agent("cleaner").await?;
    cleaner.attach_workspace_path(repo.path().into()).await?;
    let rows = creator.inner.runtime_db.execution_root_entries();
    let parent = tempfile::tempdir()?;
    let path = parent.path().canonicalize()?.join("checkout");
    let name = path.to_str().unwrap();
    let mut previous: Option<String> = None;
    for selector in ["id", "path"] {
        for case in ["legacy", "original", "missing", "changed", "rebuilt"] {
            let branch = format!("{case}-{selector}");
            let created = creator
                .create_worktree_for_workspace(
                    &workspace.workspace_id,
                    &branch,
                    "main",
                    None,
                    false,
                    ExistingWorktreePolicy::Error,
                    Some(name),
                )
                .await?;
            let id = created.execution_root_id.unwrap();
            let mut root = rows.get(&id)?.unwrap();
            let tree = root.worktree.as_mut().unwrap();
            let marker = tree
                .git_dir
                .as_ref()
                .unwrap()
                .join("holon-worktree-generation");
            match case {
                "legacy" => {
                    std::fs::remove_file(marker)?;
                    tree.generation = None;
                    rows.upsert(&root)?;
                }
                "missing" => std::fs::remove_file(marker)?,
                "changed" => std::fs::write(marker, "unrelated")?,
                "rebuilt" => {
                    git(repo.path(), &["worktree", "remove", name]);
                    git(repo.path(), &["worktree", "add", name, &branch]);
                }
                _ => {}
            }
            if case != "original" {
                assert!(
                    prepare_physical_removal(&creator.inner.runtime_db, &workspace, &root, true)
                        .is_err(),
                    "{branch}"
                );
                assert_eq!(rows.get(&id)?.unwrap(), root);
            }
            if let Some(old) = previous.take() {
                assert_ne!(old, id);
                let retry = cleaner
                    .remove_registered_worktree(&old, None, WorktreeBranchPolicy::Keep, None)
                    .await?;
                assert_eq!(retry.disposition, "already_removed");
                assert!(path.exists());
                assert_eq!(rows.get(&id)?.unwrap(), root);
            }
            let removed = cleaner
                .remove_registered_worktree_selector(
                    (selector == "id").then_some(id.as_str()),
                    (selector == "path").then_some(&path),
                    None,
                    WorktreeBranchPolicy::Keep,
                    None,
                )
                .await
                .with_context(|| branch.clone())?;
            assert!(
                removed.removed && !removed.branch_deleted && !path.exists(),
                "{branch}"
            );
            git(
                repo.path(),
                &["show-ref", "--verify", &format!("refs/heads/{branch}")],
            );
            let archived = rows.get(&id)?.unwrap();
            assert!(archived.removed_at.is_some());
            assert_eq!(
                archived.worktree.unwrap().generation,
                root.worktree.unwrap().generation
            );
            previous = Some(id);
        }
    }
    Ok(())
}

#[tokio::test]
async fn late_replacement_or_occupancy_stops_removal_and_intent_cannot_replay() -> Result<()> {
    use crate::runtime::workspace_control::BEFORE_REMOVAL_RECHECK;

    let (_home, _host, runtime) = host_backed_test_runtime().await;
    let repo = init_git_repo();
    let workspace = runtime
        .attach_workspace_path(repo.path().into())
        .await?
        .workspace;
    let db = &runtime.inner.runtime_db;
    let rows = db.execution_root_entries();
    for (branch, expected) in [("replace", "generation"), ("occupy", "active occupancy")] {
        let created = runtime
            .create_worktree_for_workspace(
                &workspace.workspace_id,
                branch,
                "main",
                None,
                false,
                ExistingWorktreePolicy::Error,
                None,
            )
            .await?;
        let path = created.worktree_path.unwrap();
        let id = created.execution_root_id.unwrap();
        let original = rows.get(&id)?.unwrap();
        let holder_id = runtime.agent_id().await?;
        let occupied = WorkspaceOccupancyRecord {
            occupancy_id: crate::ids::workspace_occupancy_id(),
            execution_root_id: id.clone(),
            workspace_id: workspace.workspace_id.clone(),
            holder_agent_id: holder_id.clone(),
            access_mode: WorkspaceAccessMode::SharedRead,
            acquired_at: chrono::Utc::now(),
            released_at: None,
        };
        let late_task = TaskRecord {
            id: format!("late-task-{branch}"),
            agent_id: holder_id,
            kind: TaskKind::CommandTask,
            status: TaskStatus::Running,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
            parent_message_id: None,
            work_item_id: None,
            summary: Some("late live task".into()),
            detail: Some(serde_json::json!({
                "execution_root_id": id,
                "workdir": path,
            })),
            recovery: None,
        };
        let hook = {
            let db = db.clone();
            let anchor = repo.path().to_owned();
            let target = path.clone();
            Box::new(move |entry: &crate::types::ExecutionRootEntry| {
                if branch == "occupy" {
                    db.tasks().upsert(&late_task).unwrap();
                } else if entry.worktree.as_ref().unwrap().removal_intent.is_some() {
                    // Pending intent fences new occupancies, not external Git.
                    assert!(db.workspace_occupancies().upsert(&occupied).is_err());
                    let name = target.to_str().unwrap();
                    git(&anchor, &["worktree", "remove", name]);
                    git(&anchor, &["worktree", "add", name, branch]);
                }
            })
        };
        let err = BEFORE_REMOVAL_RECHECK
            .scope(
                hook,
                runtime.remove_registered_worktree(&id, None, WorktreeBranchPolicy::Keep, None),
            )
            .await
            .unwrap_err();
        assert!(err.to_string().contains(expected), "{branch}: {err}");
        let interrupted = rows.get(&id)?.unwrap();
        assert!(interrupted.removed_at.is_none() && path.exists());
        if branch == "occupy" {
            assert_eq!(interrupted, original);
            continue;
        }
        let metadata = interrupted.worktree.as_ref().unwrap();
        assert!(metadata.removal_intent.is_some());
        assert_eq!(metadata.generation, original.worktree.unwrap().generation);
        assert!(prepare_physical_removal(db, &workspace, &interrupted, true).is_err());
        assert_eq!(rows.get(&id)?.unwrap(), interrupted);
        assert_eq!(git(&path, &["branch", "--show-current"]), branch);
        // Only a new explicit request can target this replacement.
        let retry = runtime
            .remove_registered_worktree(&id, None, WorktreeBranchPolicy::Keep, None)
            .await?;
        assert!(retry.removed && !path.exists());
    }
    Ok(())
}

#[tokio::test]
async fn invalid_selectors_and_missing_paths_do_not_authorize_removal() -> Result<()> {
    let (_home, _host, runtime) = host_backed_test_runtime().await;
    let repo = init_git_repo();
    let workspace = runtime
        .attach_workspace_path(repo.path().into())
        .await?
        .workspace;
    let created = runtime
        .create_worktree_for_workspace(
            &workspace.workspace_id,
            "missing",
            "main",
            None,
            false,
            ExistingWorktreePolicy::Error,
            None,
        )
        .await?;
    let path = created.worktree_path.unwrap();
    let id = created.execution_root_id.unwrap();
    let rows = runtime.inner.runtime_db.execution_root_entries();
    let registered = rows.get(&id)?.unwrap();
    let arbitrary = tempfile::tempdir()?;
    let active = runtime.agent_state().await?.active_workspace_entry;
    for (root, selector) in [
        (None, Some(repo.path())),
        (None, Some(arbitrary.path())),
        (Some("stale-id"), None),
    ] {
        runtime
            .remove_registered_worktree_selector(
                root,
                selector,
                Some("canonical"),
                WorktreeBranchPolicy::Keep,
                None,
            )
            .await
            .unwrap_err();
        assert!(repo.path().exists() && path.exists() && arbitrary.path().exists());
        assert_eq!(rows.get(&id)?.unwrap(), registered);
        assert_eq!(runtime.agent_state().await?.active_workspace_entry, active);
    }
    git(repo.path(), &["worktree", "remove", path.to_str().unwrap()]);
    let mut legacy = registered.clone();
    legacy.worktree.as_mut().unwrap().generation = None;
    rows.upsert(&legacy)?;
    runtime
        .remove_registered_worktree(&id, None, WorktreeBranchPolicy::Keep, None)
        .await
        .unwrap_err();
    assert_eq!(rows.get(&id)?.unwrap(), legacy);
    rows.upsert(&registered)?;
    let retired = runtime
        .remove_registered_worktree(&id, None, WorktreeBranchPolicy::Keep, None)
        .await?;
    assert_eq!(retired.disposition, "retired_registration");
    assert!(!retired.removed && !retired.branch_deleted);
    git(repo.path(), &["show-ref", "--verify", "refs/heads/missing"]);
    Ok(())
}

#[tokio::test]
async fn explicit_removal_blocks_on_all_real_reference_classes_and_preflight_never_switches_early(
) -> Result<()> {
    use crate::runtime::workspace::{WorkspaceExecutionObservation, WorkspaceExecutionState};

    let (_home, host, runtime) = host_backed_test_runtime().await;
    let repo = init_git_repo();
    let workspace = runtime
        .attach_workspace_path(repo.path().into())
        .await?
        .workspace;
    let created = runtime
        .create_worktree_for_workspace(
            &workspace.workspace_id,
            "feature/real-ref-protection",
            "main",
            None,
            true,
            ExistingWorktreePolicy::Error,
            None,
        )
        .await?;
    let root_id = created.execution_root_id.unwrap();
    let wt_path = created.worktree_path.unwrap();
    let db = &runtime.inner.runtime_db;

    // Clear ALL legacy occupancy rows so every test below proves protection
    // without any reliance on `workspace_occupancies`.
    db.transaction(|tx| {
        tx.execute("DELETE FROM workspace_occupancies", [])?;
        Ok(())
    })?;

    // --- 1. Read-only `return_to` preflight failures must NOT switch the caller ---
    let removed_other = runtime
        .create_worktree_for_workspace(
            &workspace.workspace_id,
            "feature/removed-return-target",
            "main",
            None,
            false,
            ExistingWorktreePolicy::Error,
            None,
        )
        .await?;
    let removed_other_id = removed_other.execution_root_id.unwrap();
    assert!(
        runtime
            .remove_registered_worktree(&removed_other_id, None, WorktreeBranchPolicy::Keep, None)
            .await?
            .removed
    );

    let pending_other = runtime
        .create_worktree_for_workspace(
            &workspace.workspace_id,
            "feature/pending-return-target",
            "main",
            None,
            false,
            ExistingWorktreePolicy::Error,
            None,
        )
        .await?;
    let pending_other_id = pending_other.execution_root_id.unwrap();
    let mut pending_entry = db.execution_root_entries().get(&pending_other_id)?.unwrap();
    pending_entry.worktree.as_mut().unwrap().removal_intent = Some("explicit:pending".into());
    db.execution_root_entries().upsert(&pending_entry)?;

    let alias_dir = tempfile::tempdir()?;
    let alias_wt = alias_dir.path().canonicalize()?.join("wt-alias");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&wt_path, &alias_wt)?;
    #[cfg(not(unix))]
    let alias_wt = wt_path.clone();

    let caller_active_before = runtime.agent_state().await?.active_workspace_entry.unwrap();
    assert_eq!(caller_active_before.execution_root_id, root_id);

    for bad_return_to in [
        root_id.as_str(),
        alias_wt.to_str().unwrap(),
        removed_other_id.as_str(),
        pending_other_id.as_str(),
    ] {
        assert!(
            runtime
                .remove_registered_worktree(
                    &root_id,
                    Some(bad_return_to),
                    WorktreeBranchPolicy::Keep,
                    None,
                )
                .await
                .is_err(),
            "bad return_to `{bad_return_to}` must fail preflight"
        );
        assert_eq!(
            runtime
                .agent_state()
                .await?
                .active_workspace_entry
                .as_ref()
                .map(|e| e.execution_root_id.as_str()),
            Some(root_id.as_str()),
            "failed return_to preflight `{bad_return_to}` must not switch caller"
        );
        assert!(wt_path.exists());
    }

    // --- 2. Each real-reference blocker class rejects BEFORE switching caller ---
    // (a) Another agent's active selection (with zero occupancy rows)
    host.create_named_agent("peer-ref", None).await?;
    let peer = host.get_public_agent("peer-ref").await?;
    peer.attach_workspace_path(repo.path().into()).await?;
    let mut peer_state = peer.agent_state().await?;
    peer_state.active_workspace_entry = Some(ActiveWorkspaceEntry {
        workspace_id: workspace.workspace_id.clone(),
        workspace_anchor: workspace.workspace_anchor.clone(),
        execution_root_id: "alias-root-id".into(),
        execution_root: alias_wt.clone(),
        projection_kind: WorkspaceProjectionKind::GitWorktreeRoot,
        access_mode: WorkspaceAccessMode::SharedRead,
        cwd: alias_wt.clone(),
        occupancy_id: None,
        projection_metadata: None,
    });
    db.agent_states().upsert_for_fixture(&peer_state)?;
    assert!(runtime
        .remove_registered_worktree(
            &root_id,
            Some("canonical"),
            WorktreeBranchPolicy::Keep,
            None
        )
        .await
        .is_err());
    assert_eq!(
        runtime
            .agent_state()
            .await?
            .active_workspace_entry
            .unwrap()
            .execution_root_id,
        root_id,
        "peer alias selection must fail preflight without switching caller"
    );
    peer_state.active_workspace_entry = None;
    db.agent_states().upsert_for_fixture(&peer_state)?;

    // (b) Nonterminal tasks (`queued`, `running`, `cancelling`)
    for status in [
        TaskStatus::Queued,
        TaskStatus::Running,
        TaskStatus::Cancelling,
    ] {
        let task = TaskRecord {
            id: format!("task-{status:?}"),
            agent_id: peer.agent_id().await?,
            kind: TaskKind::CommandTask,
            status: status.clone(),
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
            parent_message_id: None,
            work_item_id: None,
            summary: Some("live task".into()),
            detail: Some(serde_json::json!({ "workdir": alias_wt })),
            recovery: None,
        };
        db.tasks().upsert(&task)?;
        assert!(runtime
            .remove_registered_worktree(
                &root_id,
                Some("canonical"),
                WorktreeBranchPolicy::Keep,
                None,
            )
            .await
            .is_err());
        assert_eq!(
            runtime
                .agent_state()
                .await?
                .active_workspace_entry
                .unwrap()
                .execution_root_id,
            root_id,
            "nonterminal task ({status:?}) must fail preflight without switching caller"
        );
        let mut done = task;
        done.status = TaskStatus::Completed;
        db.tasks().upsert(&done)?;
    }

    // (c) Switched-away old execution (`Running`), `Cancelling`, and `ExitUnknown`
    for state in [
        WorkspaceExecutionState::Running,
        WorkspaceExecutionState::Cancelling,
        WorkspaceExecutionState::ExitUnknown,
    ] {
        let exec_id = format!("switched-away-{state:?}");
        host.registry_for_test()
            .register_live_execution_observation(WorkspaceExecutionObservation {
                execution_id: exec_id.clone(),
                holder_agent_id: peer.agent_id().await?,
                holder_incarnation: Some(peer.instance_incarnation()),
                workspace_id: Some(workspace.workspace_id.clone()),
                execution_root_id: Some(root_id.clone()),
                root_generation: None,
                execution_root_path: Some(alias_wt.clone()),
                intent: Some(crate::system::WorkspaceUsageIntent::Write),
                state,
            });
        assert!(runtime
            .remove_registered_worktree(
                &root_id,
                Some("canonical"),
                WorktreeBranchPolicy::Keep,
                None,
            )
            .await
            .is_err());
        assert_eq!(
            runtime
                .agent_state()
                .await?
                .active_workspace_entry
                .unwrap()
                .execution_root_id,
            root_id,
            "switched-away execution ({state:?}) must fail preflight without switching caller"
        );
        host.registry_for_test()
            .clear_live_execution_observation(&exec_id);
    }

    // (d) Incomplete reference snapshot (`ExecutionAssociationUnknown`)
    host.registry_for_test()
        .register_live_execution_observation(WorkspaceExecutionObservation {
            execution_id: "exec-incomplete-assoc".into(),
            holder_agent_id: peer.agent_id().await?,
            holder_incarnation: Some(peer.instance_incarnation()),
            workspace_id: None,
            execution_root_id: None,
            root_generation: None,
            execution_root_path: None,
            intent: None,
            state: WorkspaceExecutionState::Running,
        });
    assert!(runtime
        .remove_registered_worktree(
            &root_id,
            Some("canonical"),
            WorktreeBranchPolicy::Keep,
            None
        )
        .await
        .is_err());
    assert_eq!(
        runtime
            .agent_state()
            .await?
            .active_workspace_entry
            .unwrap()
            .execution_root_id,
        root_id,
        "incomplete usage snapshot must fail preflight without switching caller"
    );
    host.registry_for_test()
        .clear_live_execution_observation("exec-incomplete-assoc");

    // --- 3. Once only caller is selected (still with ZERO occupancy rows),
    //        preflight passes, switches to `canonical`, and removes safely! ---
    let removed = runtime
        .remove_registered_worktree(
            &root_id,
            Some("canonical"),
            WorktreeBranchPolicy::Keep,
            None,
        )
        .await?;
    assert!(removed.switched && removed.removed && !wt_path.exists());
    assert_eq!(
        runtime
            .agent_state()
            .await?
            .active_workspace_entry
            .unwrap()
            .projection_kind,
        WorkspaceProjectionKind::CanonicalRoot
    );
    let archived = db.execution_root_entries().get(&root_id)?.unwrap();
    assert!(archived.removed_at.is_some());
    assert!(archived
        .worktree
        .as_ref()
        .and_then(|w| w.removal_intent.as_deref())
        .is_some_and(|i| i.starts_with("explicit:")));
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn explicit_removal_barrier_races_cover_both_winners_and_symlink_aliases() -> Result<()> {
    use crate::runtime::workspace_control::BEFORE_REMOVAL_RECHECK;
    use std::sync::{Arc, Barrier};

    let (_home, host, runtime) = host_backed_test_runtime().await;
    let repo = init_git_repo();
    let workspace = runtime
        .attach_workspace_path(repo.path().into())
        .await?
        .workspace;
    host.create_named_agent("contender", None).await?;
    let contender = host.get_public_agent("contender").await?;
    contender.attach_workspace_path(repo.path().into()).await?;
    let db = &runtime.inner.runtime_db;

    // === TIMING 1: Admission wins first -> Cleanup MUST refuse ===
    {
        let created = runtime
            .create_worktree_for_workspace(
                &workspace.workspace_id,
                "race/admission-wins",
                "main",
                None,
                false,
                ExistingWorktreePolicy::Error,
                None,
            )
            .await?;
        let root_id = created.execution_root_id.unwrap();
        let wt_path = created.worktree_path.unwrap();
        let alias_dir = tempfile::tempdir()?;
        let alias_wt = alias_dir.path().canonicalize()?.join("wt-alias-1");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&wt_path, &alias_wt)?;
        #[cfg(not(unix))]
        let alias_wt = wt_path.clone();

        let entered = Arc::new(tokio::sync::Barrier::new(2));
        let done = Arc::new(tokio::sync::Barrier::new(2));

        let contender_task = {
            let contender = contender.clone();
            let alias_wt = alias_wt.clone();
            let entered = entered.clone();
            let done = done.clone();
            tokio::spawn(async move {
                let guard = contender
                    .admit_project_execution_root(
                        alias_wt.to_str(),
                        Some(&alias_wt),
                        false,
                        "race_exec",
                        crate::system::WorkspaceUsageIntent::Write,
                    )
                    .await?;
                assert!(guard.is_some());
                entered.wait().await;
                done.wait().await;
                drop(guard);
                Ok::<_, anyhow::Error>(())
            })
        };

        entered.wait().await;
        let remove_err = runtime
            .remove_registered_worktree(&root_id, None, WorktreeBranchPolicy::Keep, None)
            .await
            .unwrap_err();
        assert!(
            remove_err.to_string().contains("active occupancy"),
            "cleanup must refuse when admission won first: {remove_err:#}"
        );

        // Final-state evidence for Timing 1 (admission won):
        // - Directory & Git worktree intact
        // - Live execution reference present
        // - Intent & tombstone absent, no leaked cleanup lease
        assert!(wt_path.exists());
        assert_eq!(
            git(&wt_path, &["branch", "--show-current"]),
            "race/admission-wins"
        );
        assert!(
            !host
                .registry_for_test()
                .live_execution_observations()
                .is_empty(),
            "admitted execution reference must still be active"
        );
        let entry = db.execution_root_entries().get(&root_id)?.unwrap();
        assert!(entry.removed_at.is_none());
        assert!(entry.worktree.as_ref().unwrap().removal_intent.is_none());
        assert!(!host.registry_for_test().has_active_cleanup_lease(
            &crate::host_registry::CheckoutFenceTarget::from_root_entry(&entry)
        ));

        done.wait().await;
        contender_task.await??;
    }

    // === TIMING 2: Cleanup wins first -> Contenders MUST be rejected & revalidate after ===
    {
        let created = runtime
            .create_worktree_for_workspace(
                &workspace.workspace_id,
                "race/cleanup-wins",
                "main",
                None,
                false,
                ExistingWorktreePolicy::Error,
                None,
            )
            .await?;
        let root_id = created.execution_root_id.unwrap();
        let wt_path = created.worktree_path.unwrap();
        let alias_dir = tempfile::tempdir()?;
        let alias_wt = alias_dir.path().canonicalize()?.join("wt-alias-2");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&wt_path, &alias_wt)?;
        #[cfg(not(unix))]
        let alias_wt = wt_path.clone();

        let lease_held = Arc::new(Barrier::new(2));
        let release_cleanup = Arc::new(Barrier::new(2));
        let fired = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let hook = {
            let lease_held = lease_held.clone();
            let release_cleanup = release_cleanup.clone();
            let fired = fired.clone();
            Box::new(move |_entry: &crate::types::ExecutionRootEntry| {
                if !fired.swap(true, std::sync::atomic::Ordering::SeqCst) {
                    lease_held.wait();
                    release_cleanup.wait();
                }
            })
        };

        let cleanup_task = {
            let runtime = runtime.clone();
            let root_id = root_id.clone();
            tokio::spawn(async move {
                BEFORE_REMOVAL_RECHECK
                    .scope(
                        hook,
                        runtime.remove_registered_worktree(
                            &root_id,
                            None,
                            WorktreeBranchPolicy::Keep,
                            None,
                        ),
                    )
                    .await
            })
        };

        // Wait until cleanup owns the short cleanup lease.
        tokio::task::spawn_blocking({
            let lease_held = lease_held.clone();
            move || lease_held.wait()
        })
        .await?;

        // While cleanup holds the lease, ALL contenders (selection, execution
        // admission, and recovery admission — including via symlink alias!) MUST fail.
        assert!(
            contender
                .switch_workspace_target(WorkspaceSwitchTarget::Path(alias_wt.clone()), None)
                .await
                .is_err(),
            "selection via symlink alias must fail while cleanup holds lease"
        );
        assert!(
            contender
                .admit_project_execution_root(
                    alias_wt.to_str(),
                    Some(&alias_wt),
                    false,
                    "race_exec_blocked",
                    crate::system::WorkspaceUsageIntent::Write,
                )
                .await
                .is_err(),
            "execution admission via symlink alias must fail while cleanup holds lease"
        );
        assert!(
            host.registry_for_test()
                .enter_checkout_admission(
                    &crate::host_registry::CheckoutFenceTarget::from_root_id_and_path(
                        &root_id, &alias_wt,
                    )
                )
                .is_err(),
            "recovery/selection admission must fail while cleanup holds lease"
        );

        // Release cleanup to finish `git worktree remove` and archival.
        tokio::task::spawn_blocking({
            let release_cleanup = release_cleanup.clone();
            move || release_cleanup.wait()
        })
        .await?;

        let removed = cleanup_task.await??;
        assert!(removed.removed);

        // Final-state evidence for Timing 2 (cleanup won):
        // - Directory & Git worktree absent
        // - References empty, cleanup lease released
        // - `removal_intent` recorded and `removed_at` tombstoned
        // - Post-cleanup revalidation MUST fail
        assert!(!wt_path.exists());
        assert!(host
            .registry_for_test()
            .live_execution_observations()
            .is_empty());
        let archived = db.execution_root_entries().get(&root_id)?.unwrap();
        assert!(archived.removed_at.is_some());
        assert!(archived
            .worktree
            .as_ref()
            .and_then(|w| w.removal_intent.as_deref())
            .is_some_and(|i| i.starts_with("explicit:")));
        assert!(!host.registry_for_test().has_active_cleanup_lease(
            &crate::host_registry::CheckoutFenceTarget::from_root_entry(&archived)
        ));
        assert!(
            contender
                .switch_workspace_target(
                    WorkspaceSwitchTarget::ExecutionRootId(root_id.clone()),
                    None,
                )
                .await
                .is_err(),
            "post-cleanup revalidation must reject removed root"
        );
        assert!(
            contender
                .admit_project_execution_root(
                    wt_path.to_str(),
                    Some(&wt_path),
                    false,
                    "post_cleanup_recheck",
                    crate::system::WorkspaceUsageIntent::Write,
                )
                .await
                .is_err(),
            "post-cleanup execution revalidation must reject removed root"
        );
    }
    Ok(())
}

#[tokio::test]
async fn removal_failure_and_restart_preserve_intent_protect_new_generation_and_never_leak_lease(
) -> Result<()> {
    use crate::runtime::workspace_control::BEFORE_REMOVAL_RECHECK;
    use crate::runtime::worktree_evidence::prepare_physical_removal_with_task_real_references;

    let home = tempdir()?;
    std::fs::write(
        home.path().join("config.json"),
        r#"{"model":{"default":"openai/gpt-5.4"}}"#,
    )?;
    let repo = init_git_repo();
    let worktree_parent = canonical_tempdir()?;
    let wt_path = worktree_parent.path().join("reusable-checkout");
    let wt_path_str = wt_path.to_str().unwrap().to_owned();

    let (workspace, old_root_id, old_generation) = {
        let config = AppConfig::load_with_home(Some(home.path().to_path_buf()))?;
        let host = RuntimeHost::new_with_provider(
            config,
            Arc::new(crate::provider::StubProvider::new("unused")),
        )?;
        let runtime = host.default_runtime().await?;
        let workspace = runtime
            .attach_workspace_path(repo.path().into())
            .await?
            .workspace;
        let created = runtime
            .create_worktree_for_workspace(
                &workspace.workspace_id,
                "feature/fail-restart-old",
                "main",
                None,
                false,
                ExistingWorktreePolicy::Error,
                Some(&wt_path_str),
            )
            .await?;
        let old_root_id = created.execution_root_id.unwrap();
        let old_entry = runtime
            .inner
            .runtime_db
            .execution_root_entries()
            .get(&old_root_id)?
            .unwrap();
        let old_generation = old_entry.worktree.as_ref().unwrap().generation.clone();

        // Simulate `git worktree remove` failing AFTER `removal_intent` was
        // persisted by locking the worktree right after the post-intent recheck.
        // Wait: locking BEFORE post-intent recheck stops before Git; instead,
        // create a non-removable condition for `git worktree remove` by making
        // the worktree locked via a git worktree lock file AFTER the second
        // `BEFORE_REMOVAL_RECHECK`? Even simpler: lock the worktree in
        // `BEFORE_REMOVAL_RECHECK`? No, `recheck_explicit_removal` checks lock!
        // Instead, use `FrozenWorktreeCleanup` (auto-cleanup) on a locked
        // worktree OR inject a submodule in `BEFORE_REMOVAL_RECHECK`? Wait:
        // let's test BOTH:
        // 1) Explicit removal: make worktree directory read-only / lock right
        //    after intent, or test `git worktree remove` refusal via locked
        //    worktree in `FrozenWorktreeCleanup` AND via non-empty `.git`?
        // Actually `explicit_removal` checks `removal_dirty_files` in recheck,
        // while `git worktree remove` refuses if a submodule is initialized!
        // Let's lock via `worktree.lock` on the auto-cleanup path AND test
        // explicit removal failure by making the parent directory read-only or
        // testing explicit removal's post-intent failure!
        let anchor = repo.path().to_owned();
        let target_str = wt_path_str.clone();
        let hook = Box::new(move |entry: &crate::types::ExecutionRootEntry| {
            if entry
                .worktree
                .as_ref()
                .and_then(|w| w.removal_intent.as_deref())
                .is_some()
            {
                // Make the checkout dirty AFTER `removal_intent` is written so
                // `recheck_explicit_removal` stops removal, leaving pending
                // `removal_intent` persisted and releasing the cleanup lease.
                std::fs::write(std::path::Path::new(&target_str).join("late-file"), b"keep")
                    .unwrap();
            }
            let _ = &anchor;
        });
        let err = BEFORE_REMOVAL_RECHECK
            .scope(
                hook,
                runtime.remove_registered_worktree(
                    &old_root_id,
                    None,
                    WorktreeBranchPolicy::Keep,
                    None,
                ),
            )
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("identity"),
            "post-intent failure must not falsely report success: {err:#}"
        );
        // Cleanup lease MUST NOT remain stuck after failure.
        assert!(!host.registry_for_test().has_active_cleanup_lease(
            &crate::host_registry::CheckoutFenceTarget::from_root_id_and_path(
                &old_root_id,
                &wt_path,
            )
        ));
        let persisted = runtime
            .inner
            .runtime_db
            .execution_root_entries()
            .get(&old_root_id)?
            .unwrap();
        assert!(persisted.removed_at.is_none());
        assert!(persisted
            .worktree
            .as_ref()
            .unwrap()
            .removal_intent
            .is_some());
        assert!(wt_path.exists());
        std::fs::remove_file(wt_path.join("late-file"))?;
        host.shutdown().await?;
        (workspace, old_root_id, old_generation)
    };

    // --- Restart: reopen RuntimeHost from the same home / SQLite DB ---
    let config = AppConfig::load_with_home(Some(home.path().to_path_buf()))?;
    let restarted_host = RuntimeHost::new_with_provider(
        config,
        Arc::new(crate::provider::StubProvider::new("unused")),
    )?;
    let restarted = restarted_host.default_runtime().await?;
    let db = &restarted.inner.runtime_db;

    // 1. Pending `removal_intent` survives restart and is not permanently locked.
    let after_restart = db.execution_root_entries().get(&old_root_id)?.unwrap();
    assert!(after_restart.removed_at.is_none());
    assert!(after_restart
        .worktree
        .as_ref()
        .unwrap()
        .removal_intent
        .is_some());
    assert!(
        !restarted_host.registry_for_test().has_active_cleanup_lease(
            &crate::host_registry::CheckoutFenceTarget::from_root_entry(&after_restart)
        )
    );

    // 2. Contending selection & execution admission MUST reject the unsettled root.
    assert!(
        restarted
            .switch_workspace_target(
                WorkspaceSwitchTarget::ExecutionRootId(old_root_id.clone()),
                None,
            )
            .await
            .is_err(),
        "selection must reject root with unsettled removal_intent after restart"
    );
    assert!(
        restarted
            .admit_project_execution_root(
                wt_path.to_str(),
                Some(&wt_path),
                false,
                "post_restart_exec",
                crate::system::WorkspaceUsageIntent::Write,
            )
            .await
            .is_err(),
        "execution admission must reject root with unsettled removal_intent after restart"
    );

    // 3. Replace the path with a NEW generation checkout -> old generation's
    //    unsettled intent MUST NOT remove or prepare removal of the new generation.
    git(repo.path(), &["worktree", "remove", &wt_path_str]);
    git(
        repo.path(),
        &[
            "worktree",
            "add",
            "-b",
            "feature/fail-restart-new",
            &wt_path_str,
            "main",
        ],
    );
    let new_sentinel = wt_path.join("new-generation-sentinel.txt");
    std::fs::write(&new_sentinel, "do not delete")?;

    assert!(
        prepare_physical_removal_with_task_real_references(
            db,
            &workspace,
            &after_restart,
            false,
            None,
            &[],
        )
        .is_err(),
        "old unsettled intent must never authorize removing a replacement generation"
    );
    assert!(new_sentinel.exists());
    assert_eq!(
        db.execution_root_entries()
            .get(&old_root_id)?
            .unwrap()
            .worktree
            .unwrap()
            .generation,
        old_generation
    );
    restarted_host.shutdown().await?;
    Ok(())
}
