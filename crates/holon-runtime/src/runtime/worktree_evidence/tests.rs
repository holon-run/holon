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
