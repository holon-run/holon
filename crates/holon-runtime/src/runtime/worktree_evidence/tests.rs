use super::*;
use holon_domain::WorktreeProvenance;

fn fixture() -> Result<(tempfile::TempDir, WorkspaceEntry, ExecutionRootEntry)> {
    fixture_with_paths("repository", "checkout")
}

fn fixture_with_paths(
    repository: &str,
    checkout: &str,
) -> Result<(tempfile::TempDir, WorkspaceEntry, ExecutionRootEntry)> {
    let temp = tempfile::tempdir()?;
    let base = temp.path().canonicalize()?;
    let repository = base.join(repository);
    let checkout = base.join(checkout);
    git(
        &base,
        &[
            "init",
            "-q",
            "-b",
            "main",
            repository.to_str().context("test path")?,
        ],
    )?;
    git(
        &repository,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "base",
        ],
    )?;
    git(
        &repository,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "feature",
            checkout.to_str().context("test path")?,
        ],
    )?;
    let common = git_path(&checkout, "--git-common-dir")?;
    let admin = git_path(&checkout, "--git-dir")?;
    let generation = capture_generation(&checkout, &common, &admin)?;
    let workspace = WorkspaceEntry::new("workspace", repository, None);
    let root = ExecutionRootEntry {
        execution_root_id: "root".into(),
        workspace_id: workspace.workspace_id.clone(),
        filesystem_path: checkout,
        root_kind: WorkspaceProjectionKind::GitWorktreeRoot,
        worktree: Some(WorktreeArtifactMetadata {
            provenance: WorktreeProvenance::RuntimeCreated,
            registered_by_agent_id: None,
            registered_by_incarnation: None,
            authorized_agent_ids: Vec::new(),
            branch: Some("feature".into()),
            branch_ref: Some("refs/heads/feature".into()),
            head_commit: None,
            detached: false,
            requested_base_ref: None,
            resolved_base_commit: None,
            git_common_dir: Some(common),
            git_dir: Some(admin),
            generation: Some(generation),
            removal_intent: None,
            last_cleanup: None,
            availability: None,
        }),
        created_at: Utc::now(),
        removed_at: None,
    };
    Ok((temp, workspace, root))
}

#[test]
fn legacy_inventory_matches_unicode_paths_byte_for_byte() -> Result<()> {
    let (_temp, workspace, root) = fixture_with_paths("仓库", "检出-é")?;
    let path = &root.filesystem_path;
    let (_, _, admin) = registered_repository(&workspace, &root)?;

    // Exercise the line-delimited fallback even on Git versions with -z.
    assert!(legacy_inventory_contains(&workspace, path, admin)?);
    assert!(!legacy_inventory_contains(
        &workspace,
        &path.with_file_name("检出-e\u{301}"),
        admin,
    )?);
    verify_live_generation(&workspace, &root)?;
    assert!(require_double_absent(&workspace, &root).is_err());

    let moved = path.with_file_name("moved");
    fs::rename(path, &moved)?;
    assert!(legacy_inventory_contains(&workspace, path, admin)?);
    assert!(require_double_absent(&workspace, &root).is_err());
    fs::rename(&moved, path)?;

    git(
        &workspace.workspace_anchor,
        &["worktree", "remove", path.to_str().context("test path")?],
    )?;
    assert!(!legacy_inventory_contains(&workspace, path, admin)?);
    require_double_absent(&workspace, &root)?;
    Ok(())
}

#[cfg(unix)]
#[test]
fn legacy_inventory_does_not_confirm_a_path_truncated_at_newline() -> Result<()> {
    let (_temp, workspace, root) = fixture_with_paths("repository", "检出\nsuffix")?;
    let path = &root.filesystem_path;
    let (_, _, admin) = registered_repository(&workspace, &root)?;
    assert!(legacy_inventory_contains(&workspace, path, admin).is_err());

    let prefix = path.with_file_name("检出");
    fs::create_dir(&prefix)?;
    assert!(legacy_inventory_contains(&workspace, &prefix, admin).is_err());
    Ok(())
}

#[test]
fn replacement_at_same_path_does_not_inherit_the_previous_generation() -> Result<()> {
    let (_temp, workspace, root) = fixture()?;
    let checkout = root.filesystem_path.to_str().context("test path")?;
    let before = git(
        &workspace.workspace_anchor,
        &["worktree", "list", "--porcelain"],
    )?;
    verify_live_generation(&workspace, &root)?;
    git(
        &workspace.workspace_anchor,
        &["worktree", "remove", checkout],
    )?;
    require_double_absent(&workspace, &root)?;
    git(
        &workspace.workspace_anchor,
        &["worktree", "add", "-q", checkout, "feature"],
    )?;
    let after = git(
        &workspace.workspace_anchor,
        &["worktree", "list", "--porcelain"],
    )?;
    assert_eq!(before, after);
    assert!(verify_live_generation(&workspace, &root).is_err());
    assert!(require_double_absent(&workspace, &root).is_err());
    Ok(())
}

#[test]
fn pending_physical_removal_can_archive_after_git_succeeds() -> Result<()> {
    let (temp, workspace, root) = fixture()?;
    let db = crate::runtime_db::RuntimeDb::open_and_migrate(
        temp.path().join("runtime.db"),
        temp.path().join("runtime.lock"),
    )?;
    db.workspace_entries().upsert(&workspace)?;
    let roots = db.execution_root_entries();
    roots.upsert(&root)?;
    let intent = prepare_physical_removal(&db, &workspace, &root, false)?;
    assert!(archive_absent(&db, &workspace, &intent).is_err());
    assert_eq!(roots.get("root")?, Some(intent.clone()));

    git(
        &workspace.workspace_anchor,
        &[
            "worktree",
            "remove",
            root.filesystem_path.to_str().context("test path")?,
        ],
    )?;
    // Simulate process loss after successful Git removal and before the
    // tombstone: the only recovery input is the persisted registration.
    let recovered = roots.get("root")?.context("pending intent disappeared")?;
    archive_absent(&db, &workspace, &recovered)?;
    assert!(roots
        .get("root")?
        .context("missing tombstone")?
        .removed_at
        .is_some());
    assert!(archive_absent(&db, &workspace, &recovered).is_err());
    Ok(())
}

#[test]
fn missing_path_without_git_absence_is_not_double_absence() -> Result<()> {
    let (_temp, workspace, root) = fixture()?;
    fs::remove_dir_all(&root.filesystem_path)?;
    assert!(require_double_absent(&workspace, &root).is_err());
    Ok(())
}

#[cfg(unix)]
#[test]
fn dangling_link_is_not_double_absence() -> Result<()> {
    let (temp, workspace, root) = fixture()?;
    git(
        &workspace.workspace_anchor,
        &[
            "worktree",
            "remove",
            root.filesystem_path.to_str().context("test path")?,
        ],
    )?;
    std::os::unix::fs::symlink(temp.path().join("missing"), &root.filesystem_path)?;
    assert!(require_double_absent(&workspace, &root).is_err());
    Ok(())
}

fn init_empty_repo(path: &Path) -> Result<()> {
    fs::create_dir_all(path)?;
    git(path, &["init", "-q", "-b", "main"])?;
    git(
        path,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "base",
        ],
    )?;
    Ok(())
}

#[test]
fn preview_evidence_detects_in_place_dot_git_swap_within_same_instance() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let base = temp.path().canonicalize()?;
    let repo_a = base.join("repo-a");
    let repo_b = base.join("repo-b");
    init_empty_repo(&repo_a)?;
    init_empty_repo(&repo_b)?;

    // Register a linked worktree in repo_b, then delete its directory on disk so the
    // path is missing on disk, absent from repo_a, and STILL listed in repo_b's inventory.
    let listed_in_b = base.join("missing-but-listed-in-b");
    git(
        &repo_b,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "feat-b",
            listed_in_b.to_str().context("path")?,
        ],
    )?;
    fs::remove_dir_all(&listed_in_b)?;

    let ws_a = WorkspaceEntry::new("ws-a", repo_a.clone(), None);
    let legacy_first = ExecutionRootEntry {
        execution_root_id: "legacy-1".into(),
        workspace_id: ws_a.workspace_id.clone(),
        filesystem_path: base.join("truly-absent"),
        root_kind: WorkspaceProjectionKind::GitWorktreeRoot,
        worktree: None,
        created_at: Utc::now(),
        removed_at: None,
    };
    let legacy_second = ExecutionRootEntry {
        execution_root_id: "legacy-2".into(),
        workspace_id: ws_a.workspace_id.clone(),
        filesystem_path: listed_in_b,
        root_kind: WorkspaceProjectionKind::GitWorktreeRoot,
        worktree: None,
        created_at: Utc::now(),
        removed_at: None,
    };

    let original_anchor_handle = same_file::Handle::from_path(&repo_a)?;
    let mut cache = PreviewWorktreeEvidence::new();

    // First legacy query caches repo_a's inventory.
    cache.require_legacy_absence(std::slice::from_ref(&ws_a), &legacy_first)?;

    // Keep repo_a's directory intact (unchanged anchor inode) and swap only .git from repo_b.
    let backup_git = base.join("repo-a-git-backup");
    fs::rename(repo_a.join(".git"), &backup_git)?;
    fs::rename(repo_b.join(".git"), repo_a.join(".git"))?;
    assert_eq!(
        same_file::Handle::from_path(&repo_a)?,
        original_anchor_handle,
        "test requires unchanged anchor directory inode"
    );

    // Second legacy query on the SAME PreviewWorktreeEvidence instance must detect the
    // swapped .git directory and fail closed instead of reusing repo_a's cached absence.
    let err = cache
        .require_legacy_absence(std::slice::from_ref(&ws_a), &legacy_second)
        .expect_err("swapping .git in place within a single preview must not report absent");
    assert!(
        err.to_string().contains("unavailable or changed"),
        "unexpected error: {err:#}"
    );

    // Restore repo_a/.git, then replace repo_a/.git with a gitfile pointing to repo_b's
    // git directory between two queries on the SAME PreviewWorktreeEvidence instance.
    fs::rename(repo_a.join(".git"), repo_b.join(".git"))?;
    fs::rename(&backup_git, repo_a.join(".git"))?;
    let mut cache_gitfile_swap = PreviewWorktreeEvidence::new();
    cache_gitfile_swap.require_legacy_absence(std::slice::from_ref(&ws_a), &legacy_first)?;
    fs::rename(repo_a.join(".git"), &backup_git)?;
    fs::write(
        repo_a.join(".git"),
        format!("gitdir: {}\n", repo_b.join(".git").display()),
    )?;
    assert_eq!(
        same_file::Handle::from_path(&repo_a)?,
        original_anchor_handle
    );
    let err = cache_gitfile_swap
        .require_legacy_absence(std::slice::from_ref(&ws_a), &legacy_second)
        .expect_err("replacing .git dir with a gitfile within a single preview must fail closed");
    assert!(
        err.to_string().contains("unavailable or changed"),
        "unexpected error: {err:#}"
    );
    Ok(())
}

#[test]
fn preview_evidence_detects_gitfile_and_commondir_drift_within_same_instance() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let base = temp.path().canonicalize()?;

    // Case 1: Main repositories backed by `.git` gitfiles (`--separate-git-dir`).
    let repo_a = base.join("sep-repo-a");
    let gitdir_a = base.join("sep-gitdir-a");
    let repo_b = base.join("sep-repo-b");
    let gitdir_b = base.join("sep-gitdir-b");
    fs::create_dir_all(&repo_a)?;
    fs::create_dir_all(&repo_b)?;
    git(
        &repo_a,
        &[
            "init",
            "-q",
            "-b",
            "main",
            "--separate-git-dir",
            gitdir_a.to_str().context("path")?,
        ],
    )?;
    git(
        &repo_b,
        &[
            "init",
            "-q",
            "-b",
            "main",
            "--separate-git-dir",
            gitdir_b.to_str().context("path")?,
        ],
    )?;

    // Case 1a: Overwrite the `.git` gitfile IN PLACE (preserving both anchor and gitfile inodes)
    // to point at repo_b's gitdir.
    let dot_git_a = repo_a.join(".git");
    assert!(fs::symlink_metadata(&dot_git_a)?.is_file());
    let original_gitfile_bytes = fs::read(&dot_git_a)?;
    let original_gitfile_handle = same_file::Handle::from_path(&dot_git_a)?;
    let gitfile_b_bytes = fs::read(repo_b.join(".git"))?;

    let snap_sep = RepositoryIdentitySnapshot::capture_before_git(&repo_a)?;
    assert_eq!(snap_sep.common_dir.path, gitdir_a);
    snap_sep.verify_live(&repo_a)?;

    {
        let mut f = OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(&dot_git_a)?;
        f.write_all(&gitfile_b_bytes)?;
        f.sync_all()?;
    }
    assert_eq!(
        same_file::Handle::from_path(&dot_git_a)?,
        original_gitfile_handle,
        "test requires unchanged gitfile inode"
    );
    assert!(
        snap_sep.verify_live(&repo_a).is_err(),
        "in-place gitfile overwrite must fail live identity verification"
    );

    // Case 1b: Restore gitfile, keep anchor and gitfile untouched, and swap gitdir_a with gitdir_b.
    fs::write(&dot_git_a, &original_gitfile_bytes)?;
    let snap_sep_2 = RepositoryIdentitySnapshot::capture_before_git(&repo_a)?;
    snap_sep_2.verify_live(&repo_a)?;

    let backup_gitdir = base.join("sep-gitdir-a-backup");
    fs::rename(&gitdir_a, &backup_gitdir)?;
    fs::rename(&gitdir_b, &gitdir_a)?;
    assert!(
        snap_sep_2.verify_live(&repo_a).is_err(),
        "swapping separate gitdir behind an unchanged gitfile must fail live identity verification"
    );

    // Case 2: Linked worktree (`.git` gitfile + `commondir` relative pointer `../..`):
    // verify both RepositoryIdentitySnapshot and (when Git supports `-z`) PreviewWorktreeEvidence
    // detect gitfile overwrite and underlying common-dir replacement.
    let main_a = base.join("linked-main-a");
    let main_b = base.join("linked-main-b");
    init_empty_repo(&main_a)?;
    init_empty_repo(&main_b)?;
    let wt_a = base.join("linked-wt-a");
    let wt_b = base.join("linked-wt-b");
    git(
        &main_a,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "wt-branch-a",
            wt_a.to_str().context("path")?,
        ],
    )?;
    git(
        &main_b,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "wt-branch-b",
            wt_b.to_str().context("path")?,
        ],
    )?;

    let snap = RepositoryIdentitySnapshot::capture_before_git(&wt_a)?;
    assert_eq!(snap.common_dir.path, main_a.join(".git"));
    snap.verify_live(&wt_a)?;

    // Case 2a: Swap underlying common dir behind an unchanged gitfile + commondir file.
    let backup_main_git = base.join("linked-main-a-git-backup");
    fs::rename(main_a.join(".git"), &backup_main_git)?;
    fs::rename(main_b.join(".git"), main_a.join(".git"))?;
    assert!(
        snap.verify_live(&wt_a).is_err(),
        "swapping underlying common dir behind gitfile+commondir must fail closed"
    );
    fs::rename(main_a.join(".git"), main_b.join(".git"))?;
    fs::rename(&backup_main_git, main_a.join(".git"))?;

    // Case 2b: Overwrite `commondir` file in place (preserving inode) to point at main_b/.git.
    let wt_admin = main_a.join(".git/worktrees/linked-wt-a");
    let commondir_file = wt_admin.join("commondir");
    let original_commondir_bytes = fs::read(&commondir_file)?;
    let original_commondir_handle = same_file::Handle::from_path(&commondir_file)?;
    let snap_commondir = RepositoryIdentitySnapshot::capture_before_git(&wt_a)?;
    {
        let mut f = OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(&commondir_file)?;
        f.write_all(format!("{}\n", main_b.join(".git").display()).as_bytes())?;
        f.sync_all()?;
    }
    assert_eq!(
        same_file::Handle::from_path(&commondir_file)?,
        original_commondir_handle
    );
    assert!(
        snap_commondir.verify_live(&wt_a).is_err(),
        "in-place commondir overwrite must fail closed"
    );
    fs::write(&commondir_file, &original_commondir_bytes)?;

    // Case 2c: On Git versions supporting `--porcelain -z` (where linked worktrees can be
    // queried directly as inventory anchors), verify same-instance PreviewWorktreeEvidence
    // rejects an in-place gitfile overwrite between two legacy queries.
    let ws_wt_a = WorkspaceEntry::new("ws-wt-a", wt_a.clone(), None);
    let legacy_1 = ExecutionRootEntry {
        execution_root_id: "legacy-wt-1".into(),
        workspace_id: ws_wt_a.workspace_id.clone(),
        filesystem_path: base.join("wt-absent-1"),
        root_kind: WorkspaceProjectionKind::GitWorktreeRoot,
        worktree: None,
        created_at: Utc::now(),
        removed_at: None,
    };
    let legacy_2 = ExecutionRootEntry {
        execution_root_id: "legacy-wt-2".into(),
        workspace_id: ws_wt_a.workspace_id.clone(),
        filesystem_path: base.join("wt-absent-2"),
        root_kind: WorkspaceProjectionKind::GitWorktreeRoot,
        worktree: None,
        created_at: Utc::now(),
        removed_at: None,
    };
    let mut cache_wt = PreviewWorktreeEvidence::new();
    if cache_wt
        .require_legacy_absence(std::slice::from_ref(&ws_wt_a), &legacy_1)
        .is_ok()
    {
        let wt_gitfile_b = fs::read(wt_b.join(".git"))?;
        let mut f = OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(wt_a.join(".git"))?;
        f.write_all(&wt_gitfile_b)?;
        f.sync_all()?;
        assert!(
            cache_wt
                .require_legacy_absence(std::slice::from_ref(&ws_wt_a), &legacy_2)
                .is_err(),
            "in-place gitfile overwrite on a linked worktree preview must fail closed"
        );
    }
    Ok(())
}
