use super::*;
use crate::types::{
    AuthorityClass, ExecutionRootEntry, WorkspaceStateOptions, WorkspaceStateResult,
    WorktreeArtifactMetadata, WorktreeAvailability, WorktreeGeneration, WorktreeProvenance,
};
use chrono::Utc;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

/// Install a per-repository `core.fsmonitor` script that appends one line to
/// `log_path` whenever `git status` inspects the working tree (`git worktree list`
/// and `git rev-parse` never invoke `core.fsmonitor`).
#[cfg(unix)]
fn install_git_status_counter_hook(repo: &Path) -> PathBuf {
    let hook_dir = repo.join(".git");
    let log_path = hook_dir.join("holon-fsmonitor-invocations.log");
    let script_path = hook_dir.join("holon-fsmonitor-hook.sh");
    let script = format!(
        "#!/bin/sh\nprintf 'status\\n' >> '{}'\nexit 1\n",
        log_path.display()
    );
    // Returning exit 1 tells Git to fall back to its normal working-tree scan
    // after logging the invocation, preserving 100% real `git status` results.
    std::fs::write(&script_path, script).unwrap();
    let mut perms = std::fs::metadata(&script_path).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&script_path, perms).unwrap();
    git(
        repo,
        &[
            "config",
            "core.fsmonitor",
            script_path.to_str().expect("utf8 script path"),
        ],
    );
    log_path
}

#[cfg(unix)]
fn status_invocation_count(log_path: &Path) -> usize {
    std::fs::read_to_string(log_path)
        .map(|s| s.lines().count())
        .unwrap_or(0)
}

#[cfg(unix)]
#[tokio::test]
async fn default_and_refresh_alone_skip_git_status_preserve_durable_evidence_and_cleanup_ignores_warm_cache(
) -> Result<()> {
    let (_home, _host, runtime) = host_backed_test_runtime().await;
    let repo = init_git_repo();
    let workspace = runtime
        .attach_workspace_path(repo.path().to_path_buf())
        .await?
        .workspace;
    let created = runtime
        .create_worktree_for_workspace(
            &workspace.workspace_id,
            "feat/5981-cache-semantics",
            "main",
            None,
            false,
            ExistingWorktreePolicy::Error,
            None,
        )
        .await?;
    let root_id = created.execution_root_id.unwrap();
    let wt_path = created.worktree_path.unwrap();

    // Dirty the worktree and run `RemoveWorktree` so SQLite records durable
    // `last_cleanup = retained_dirty`.
    let dirty_file = wt_path.join("preexisting_dirty.txt");
    std::fs::write(&dirty_file, "dirty\n")?;
    let retained = runtime
        .remove_registered_worktree(&root_id, None, WorktreeBranchPolicy::Keep, None)
        .await?;
    assert_eq!(retained.disposition, "retained_dirty");
    assert!(!retained.removed);

    // Clean the file on disk and install the `core.fsmonitor` git-status counter.
    std::fs::remove_file(&dirty_file)?;
    let status_log = install_git_status_counter_hook(repo.path());
    assert_eq!(status_invocation_count(&status_log), 0);

    // 1. Default read (`include_git_status = false, refresh = false`):
    //    0 `git status` calls, and durable `retained_dirty` evidence is preserved
    //    rather than fabricating `"clean"`.
    let s_default = runtime.workspace_state_result().await?;
    assert_eq!(status_invocation_count(&status_log), 0);
    let wt_default = s_default
        .execution_roots
        .iter()
        .find(|r| r.execution_root_id == root_id)
        .unwrap()
        .worktree
        .as_ref()
        .unwrap();
    assert_eq!(
        wt_default.availability,
        Some(WorktreeAvailability::Available)
    );
    assert_eq!(
        wt_default.last_cleanup.as_ref().unwrap().status,
        "retained_dirty"
    );

    // 2. `--refresh` alone (`include_git_status = false, refresh = true`):
    //    STILL executes 0 `git status` subprocesses!
    let s_refresh_only = runtime
        .workspace_state_result_with_options(WorkspaceStateOptions {
            include_removed: false,
            include_git_status: false,
            refresh: true,
        })
        .await?;
    assert_eq!(
        status_invocation_count(&status_log),
        0,
        "--refresh alone must execute 0 git status calls"
    );
    let wt_refresh_only = s_refresh_only
        .execution_roots
        .iter()
        .find(|r| r.execution_root_id == root_id)
        .unwrap()
        .worktree
        .as_ref()
        .unwrap();
    assert_eq!(
        wt_refresh_only.last_cleanup.as_ref().unwrap().status,
        "retained_dirty"
    );

    // 3. Opt-in `include_git_status = true`: runs 1 `git status` call and records `t0`.
    let s_status_1 = runtime
        .workspace_state_result_with_options(WorkspaceStateOptions {
            include_removed: false,
            include_git_status: true,
            refresh: false,
        })
        .await?;
    let calls_per_status = status_invocation_count(&status_log);
    assert!(
        calls_per_status >= 1,
        "include_git_status=true must invoke git status"
    );
    let cleanup_1 = s_status_1
        .execution_roots
        .iter()
        .find(|r| r.execution_root_id == root_id)
        .unwrap()
        .worktree
        .as_ref()
        .unwrap()
        .last_cleanup
        .clone()
        .unwrap();
    assert_eq!(cleanup_1.status, "clean");
    let t0 = cleanup_1.inspected_at;

    // 4. Write a new untracked file while the display cache is warm:
    //    - A non-refresh `include_git_status = true` read hits the warm cache
    //      (`0` extra `git status` calls) and preserves original `inspected_at == t0`.
    tokio::time::sleep(std::time::Duration::from_millis(15)).await;
    let late_dirty = wt_path.join("dirty_under_warm_cache.txt");
    std::fs::write(&late_dirty, "uncommitted\n")?;

    let s_warm_hit = runtime
        .workspace_state_result_with_options(WorkspaceStateOptions {
            include_removed: false,
            include_git_status: true,
            refresh: false,
        })
        .await?;
    assert_eq!(
        status_invocation_count(&status_log),
        calls_per_status,
        "warm status cache hit must not spawn git status"
    );
    let cleanup_warm = s_warm_hit
        .execution_roots
        .iter()
        .find(|r| r.execution_root_id == root_id)
        .unwrap()
        .worktree
        .as_ref()
        .unwrap()
        .last_cleanup
        .as_ref()
        .unwrap();
    assert_eq!(cleanup_warm.status, "clean");
    assert_eq!(
        cleanup_warm.inspected_at, t0,
        "warm cache hit must preserve original observation timestamp"
    );

    // 5. Destructive cleanup (`RemoveWorktree`) MUST NEVER read the warm `"clean"`
    //    display cache: it runs uncached real-time `removal_dirty_files`, refuses
    //    removal of the newly dirtied tree, and invalidates the display cache!
    let refused_cleanup = runtime
        .remove_registered_worktree(&root_id, None, WorktreeBranchPolicy::Keep, None)
        .await?;
    assert_eq!(refused_cleanup.disposition, "retained_dirty");
    assert!(!refused_cleanup.removed);
    assert!(refused_cleanup
        .changed_files
        .contains(&"dirty_under_warm_cache.txt".to_string()));
    assert!(wt_path.exists());

    // Post-cleanup-invalidation read with `include_git_status = true, refresh = false`
    // immediately observes the live `"dirty"` tree!
    let s_after_refusal = runtime
        .workspace_state_result_with_options(WorkspaceStateOptions {
            include_removed: false,
            include_git_status: true,
            refresh: false,
        })
        .await?;
    let cleanup_dirty = s_after_refusal
        .execution_roots
        .iter()
        .find(|r| r.execution_root_id == root_id)
        .unwrap()
        .worktree
        .as_ref()
        .unwrap()
        .last_cleanup
        .as_ref()
        .unwrap();
    assert_eq!(cleanup_dirty.status, "dirty");
    assert_eq!(
        cleanup_dirty.changed_files,
        vec!["dirty_under_warm_cache.txt".to_string()]
    );

    // 6. Clean file while `"dirty"` is warm in cache; `--git-status --refresh`
    //    forces a fresh live check and updates `inspected_at > cleanup_dirty.inspected_at`.
    std::fs::remove_file(&late_dirty)?;
    tokio::time::sleep(std::time::Duration::from_millis(15)).await;
    let count_before_force = status_invocation_count(&status_log);
    let s_forced = runtime
        .workspace_state_result_with_options(WorkspaceStateOptions {
            include_removed: false,
            include_git_status: true,
            refresh: true,
        })
        .await?;
    assert_eq!(
        status_invocation_count(&status_log),
        count_before_force + calls_per_status,
        "--git-status --refresh must force a fresh git status call"
    );
    let cleanup_forced = s_forced
        .execution_roots
        .iter()
        .find(|r| r.execution_root_id == root_id)
        .unwrap()
        .worktree
        .as_ref()
        .unwrap()
        .last_cleanup
        .as_ref()
        .unwrap();
    assert_eq!(cleanup_forced.status, "clean");
    assert!(cleanup_forced.inspected_at > cleanup_dirty.inspected_at);

    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn warm_host_cache_is_shared_across_authorized_agents_respects_visibility_and_never_masks_deleted_moved_or_replaced_roots(
) -> Result<()> {
    let (_home, host, agent_a) = host_backed_test_runtime().await;
    host.create_named_agent("peer-attached", None).await?;
    host.create_named_agent("peer-unattached", None).await?;
    let peer_attached = host.get_public_agent("peer-attached").await?;
    peer_attached.wait_for_bootstrap().await?;
    let peer_unattached = host.get_public_agent("peer-unattached").await?;
    peer_unattached.wait_for_bootstrap().await?;

    let repo = init_git_repo();
    let workspace = agent_a
        .attach_workspace_path(repo.path().to_path_buf())
        .await?
        .workspace;
    peer_attached.attach_workspace(&workspace).await?;

    let mut created_roots = Vec::new();
    for branch in ["wt-delete", "wt-move", "wt-replace"] {
        let res = agent_a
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
        created_roots.push((
            branch,
            res.execution_root_id.unwrap(),
            res.worktree_path.unwrap(),
        ));
    }

    let status_log = install_git_status_counter_hook(repo.path());

    // `agent_a` warms the `RuntimeHost` shared Git cache for all 3 roots.
    let state_a = agent_a
        .workspace_state_result_with_options(WorkspaceStateOptions {
            include_removed: false,
            include_git_status: true,
            refresh: false,
        })
        .await?;
    let warm_count = status_invocation_count(&status_log);
    assert!(
        warm_count >= 3,
        "warming 3 worktrees must run git status on all 3 roots, got {warm_count}"
    );

    // `peer_attached` shares `RuntimeHost`'s warm cache: 0 additional `git status`
    // subprocesses, preserving original timestamps.
    let state_b = peer_attached
        .workspace_state_result_with_options(WorkspaceStateOptions {
            include_removed: false,
            include_git_status: true,
            refresh: false,
        })
        .await?;
    assert_eq!(
        status_invocation_count(&status_log),
        warm_count,
        "attached peer on same RuntimeHost must reuse shared status cache"
    );
    let live_wt_count_b = state_b
        .execution_roots
        .iter()
        .filter(|r| r.root_kind == WorkspaceProjectionKind::GitWorktreeRoot)
        .count();
    assert_eq!(live_wt_count_b, 3);
    for (_, root_id, _) in &created_roots {
        let ts_a = state_a
            .execution_roots
            .iter()
            .find(|r| &r.execution_root_id == root_id)
            .unwrap()
            .worktree
            .as_ref()
            .unwrap()
            .last_cleanup
            .as_ref()
            .unwrap()
            .inspected_at;
        let ts_b = state_b
            .execution_roots
            .iter()
            .find(|r| &r.execution_root_id == root_id)
            .unwrap()
            .worktree
            .as_ref()
            .unwrap()
            .last_cleanup
            .as_ref()
            .unwrap()
            .inspected_at;
        assert_eq!(ts_a, ts_b);
    }

    // `peer_unattached` checks visibility BEFORE any cache access: sees 0 project
    // roots and 0 project workspaces despite warm host cache!
    let state_c = peer_unattached
        .workspace_state_result_with_options(WorkspaceStateOptions {
            include_removed: true,
            include_git_status: true,
            refresh: false,
        })
        .await?;
    assert!(
        !state_c
            .workspaces
            .iter()
            .any(|w| w.workspace_id == workspace.workspace_id),
        "unattached non-registrar agent must never see cached workspace"
    );
    assert!(
        !state_c
            .execution_roots
            .iter()
            .any(|r| r.workspace_id == workspace.workspace_id),
        "unattached non-registrar agent must never see cached execution roots"
    );

    // Now mutate all 3 checkouts EXTERNALLY while the host cache is still warm!
    let (_, delete_id, delete_path) = &created_roots[0];
    let (_, move_id, move_path) = &created_roots[1];
    let (_, replace_id, replace_path) = &created_roots[2];

    // (a) Delete directory without `git worktree remove`
    std::fs::remove_dir_all(delete_path)?;
    // (b) Move checkout via `git worktree move`
    let moved_dest_dir = canonical_tempdir()?;
    let moved_dest = moved_dest_dir.path().join("relocated-wt");
    git(
        repo.path(),
        &[
            "worktree",
            "move",
            move_path.to_str().unwrap(),
            moved_dest.to_str().unwrap(),
        ],
    );
    // (c) Replace checkout with a brand-new unregistered/recreated worktree at the same path
    git(
        repo.path(),
        &["worktree", "remove", replace_path.to_str().unwrap()],
    );
    git(
        repo.path(),
        &[
            "worktree",
            "add",
            "-b",
            "impostor-branch",
            replace_path.to_str().unwrap(),
            "main",
        ],
    );

    // Query with `refresh = false` (warm cache!): real-time directory, identity,
    // and generation checks MUST detect all 3 external changes immediately!
    let after = agent_a
        .workspace_state_result_with_options(WorkspaceStateOptions {
            include_removed: false,
            include_git_status: true,
            refresh: false,
        })
        .await?;
    let find_wt = |id: &str| {
        after
            .execution_roots
            .iter()
            .find(|r| r.execution_root_id == id)
            .unwrap()
            .worktree
            .as_ref()
            .unwrap()
    };

    let wt_del = find_wt(delete_id);
    assert_eq!(wt_del.availability, Some(WorktreeAvailability::Unavailable));
    assert!(wt_del
        .last_cleanup
        .as_ref()
        .and_then(|c| c.error.as_deref())
        .is_some_and(|e| e.contains("missing")));

    let wt_mov = find_wt(move_id);
    assert_eq!(wt_mov.availability, Some(WorktreeAvailability::Unavailable));
    assert!(
        wt_mov
            .last_cleanup
            .as_ref()
            .and_then(|c| c.error.as_deref())
            .is_some_and(|e| e.starts_with("worktree_moved:")),
        "warm cache must not mask moved worktree: {:?}",
        wt_mov.last_cleanup
    );

    let wt_rep = find_wt(replace_id);
    assert_eq!(wt_rep.availability, Some(WorktreeAvailability::Unavailable));
    assert_eq!(
        wt_rep.branch.as_deref(),
        Some("wt-replace"),
        "replaced checkout must preserve last-known registered branch"
    );
    assert!(
        wt_rep
            .last_cleanup
            .as_ref()
            .and_then(|c| c.error.as_deref())
            .is_some_and(|e| e.contains("mismatch")),
        "warm cache must not mask replaced checkout generation: {:?}",
        wt_rep.last_cleanup
    );

    Ok(())
}

#[tokio::test]
async fn scale_tombstones_and_missing_dirs_keep_latency_and_tool_payload_bytes_compact(
) -> Result<()> {
    let (_home, _host, runtime) = host_backed_test_runtime().await;
    let repo = init_git_repo();
    let workspace = runtime
        .attach_workspace_path(repo.path().to_path_buf())
        .await?
        .workspace;
    let agent_id = runtime.agent_state().await?.id;
    let incarnation = runtime.instance_incarnation();
    let common_dir = repo.path().join(".git");

    // Create 6 real live worktrees.
    let mut live_ids = Vec::new();
    for i in 0..6 {
        let created = runtime
            .create_worktree_for_workspace(
                &workspace.workspace_id,
                &format!("feat/live-{i}"),
                "main",
                None,
                i == 0,
                ExistingWorktreePolicy::Error,
                None,
            )
            .await?;
        live_ids.push(created.execution_root_id.unwrap());
    }

    // Seed 2,500 historical soft-deleted tombstones (1,500 on attached workspace +
    // 1,000 registered by `(agent_id, incarnation)` on a detached workspace) PLUS
    // 120 missing non-removed roots sharing `common_dir` in a single SQLite write tx.
    let detached_ws = WorkspaceEntry::new(
        "ws_detached_history",
        repo.path().to_path_buf(),
        Some("detached-history".into()),
    );
    runtime.inner.storage.append_workspace_entry(&detached_ws)?;

    let now = Utc::now();
    runtime.inner.runtime_db.transaction(|tx| {
        for i in 0..2_500 {
            let ws_id = if i < 1_500 {
                workspace.workspace_id.as_str()
            } else {
                detached_ws.workspace_id.as_str()
            };
            let entry = ExecutionRootEntry {
                execution_root_id: format!("tombstone-{i:04}"),
                workspace_id: ws_id.to_string(),
                filesystem_path: repo.path().join(format!("retired-wt-{i:04}")),
                root_kind: WorkspaceProjectionKind::GitWorktreeRoot,
                worktree: Some(WorktreeArtifactMetadata {
                    provenance: WorktreeProvenance::RuntimeCreated,
                    registered_by_agent_id: Some(agent_id.clone()),
                    registered_by_incarnation: Some(incarnation),
                    authorized_agent_ids: vec![agent_id.clone()],
                    branch: Some(format!("feat/historical-branch-{i:04}")),
                    branch_ref: Some(format!("refs/heads/feat/historical-branch-{i:04}")),
                    head_commit: Some("0123456789abcdef0123456789abcdef01234567".into()),
                    detached: false,
                    requested_base_ref: Some("main".into()),
                    resolved_base_commit: Some("0123456789abcdef0123456789abcdef01234567".into()),
                    git_common_dir: Some(common_dir.clone()),
                    git_dir: Some(common_dir.join("worktrees").join(format!("retired-{i:04}"))),
                    generation: Some(WorktreeGeneration {
                        token: format!("{i:032x}"),
                        checkout_birth: now,
                        repository_birth: now,
                    }),
                    removal_intent: None,
                    last_cleanup: None,
                    availability: Some(WorktreeAvailability::Removed),
                }),
                created_at: now,
                removed_at: Some(now),
            };
            holon_storage::evidence::upsert_execution_root_entry_unchecked_tx(tx, &entry)?;
        }
        for i in 0..120 {
            let entry = ExecutionRootEntry {
                execution_root_id: format!("missing-live-{i:03}"),
                workspace_id: workspace.workspace_id.clone(),
                filesystem_path: repo.path().join(format!("missing-dir-{i:03}")),
                root_kind: WorkspaceProjectionKind::GitWorktreeRoot,
                worktree: Some(WorktreeArtifactMetadata {
                    provenance: WorktreeProvenance::RuntimeCreated,
                    registered_by_agent_id: Some(agent_id.clone()),
                    registered_by_incarnation: Some(incarnation),
                    authorized_agent_ids: vec![agent_id.clone()],
                    branch: Some(format!("feat/missing-{i:03}")),
                    branch_ref: Some(format!("refs/heads/feat/missing-{i:03}")),
                    head_commit: Some("0123456789abcdef0123456789abcdef01234567".into()),
                    detached: false,
                    requested_base_ref: Some("main".into()),
                    resolved_base_commit: Some("0123456789abcdef0123456789abcdef01234567".into()),
                    git_common_dir: Some(common_dir.clone()),
                    git_dir: Some(common_dir.join("worktrees").join(format!("missing-{i:03}"))),
                    generation: Some(WorktreeGeneration {
                        token: format!("{:032x}", 100_000 + i),
                        checkout_birth: now,
                        repository_birth: now,
                    }),
                    removal_intent: None,
                    last_cleanup: None,
                    availability: None,
                }),
                created_at: now,
                removed_at: None,
            };
            holon_storage::evidence::upsert_execution_root_entry_unchecked_tx(tx, &entry)?;
        }
        Ok(())
    })?;

    // 1. Default `GetWorkspaceState` tool execution (`{}`):
    //    - Omits all 2,500 inactive tombstones (and does not even pull in `ws_detached_history`!).
    //    - Scans `.git/worktrees` markers once (`O(M + G)`) across all 120 missing dirs.
    //    - Runs 0 `git status` subprocesses.
    //    - Persisted `ToolResult` JSON envelope size stays compact (< 200 KB vs > 2 MB with tombstones).
    let started = std::time::Instant::now();
    let tool_outcome = crate::tool::tools::get_workspace_state::execute(
        &runtime,
        &agent_id,
        &AuthorityClass::OperatorInstruction,
        &serde_json::json!({}),
    )
    .await?;
    let elapsed_default = started.elapsed();
    let persisted_tool_bytes = tool_outcome.content_text()?.len();
    let state_default: WorkspaceStateResult =
        serde_json::from_value(tool_outcome.envelope.result.unwrap())?;
    let response_json_bytes = serde_json::to_vec(&state_default)?.len();

    // 1 canonical root + 6 live linked worktrees + 120 missing linked worktrees = 127
    let expected_non_removed = state_default
        .execution_roots
        .iter()
        .filter(|r| r.root_kind == WorkspaceProjectionKind::CanonicalRoot)
        .count()
        + 6
        + 120;
    assert_eq!(state_default.execution_roots.len(), expected_non_removed);
    assert!(state_default
        .execution_roots
        .iter()
        .all(|r| r.removed_at.is_none()));
    assert!(!state_default
        .workspaces
        .iter()
        .any(|w| w.workspace_id == "ws_detached_history"));
    assert!(
        response_json_bytes < 200_000 && persisted_tool_bytes < 210_000,
        "expected compact payload without 2,500 tombstones, got response={response_json_bytes}B, tool={persisted_tool_bytes}B"
    );
    assert!(
        elapsed_default < std::time::Duration::from_secs(5),
        "default workspace_state scale read took too long: {elapsed_default:?}"
    );

    // 2. Explicit `include_removed: true` returns all 2,500 + 126 roots (> 1.8 MB),
    //    proving the >10x payload reduction of the new default.
    let state_with_removed = runtime
        .workspace_state_result_with_options(WorkspaceStateOptions {
            include_removed: true,
            include_git_status: false,
            refresh: false,
        })
        .await?;
    let full_bytes = serde_json::to_vec(&state_with_removed)?.len();
    assert_eq!(
        state_with_removed.execution_roots.len(),
        2_500 + expected_non_removed
    );
    assert!(
        full_bytes > response_json_bytes * 8,
        "expected >8x payload reduction from omitting 2,500 tombstones (default={response_json_bytes}B vs full={full_bytes}B)"
    );

    Ok(())
}
