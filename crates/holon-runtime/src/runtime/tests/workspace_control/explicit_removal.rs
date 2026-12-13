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
        let occupied = WorkspaceOccupancyRecord {
            occupancy_id: crate::ids::workspace_occupancy_id(),
            execution_root_id: id.clone(),
            workspace_id: workspace.workspace_id.clone(),
            holder_agent_id: runtime.agent_id().await?,
            access_mode: WorkspaceAccessMode::SharedRead,
            acquired_at: chrono::Utc::now(),
            released_at: None,
        };
        let hook = {
            let db = db.clone();
            let anchor = repo.path().to_owned();
            let target = path.clone();
            Box::new(move |entry: &crate::types::ExecutionRootEntry| {
                if branch == "occupy" {
                    db.workspace_occupancies().upsert(&occupied).unwrap();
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
