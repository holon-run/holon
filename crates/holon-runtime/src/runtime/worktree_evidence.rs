//! Fresh filesystem and Git evidence. No database or occupancy decisions live here.

use crate::system::WorkspaceProjectionKind;
use crate::types::{ExecutionRootEntry, WorkspaceEntry};
use anyhow::{bail, ensure, Context, Result};
use chrono::{DateTime, Utc};
use holon_domain::{WorktreeArtifactMetadata, WorktreeGeneration};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::Command;

const MARKER: &str = "holon-worktree-generation";

/// Check each path component without following links. An inaccessible or
/// replaced ancestor must not look like a missing leaf.
fn ordinary_directory(path: &Path) -> Result<Option<fs::Metadata>> {
    ensure!(path.is_absolute(), "expected absolute registered path");
    let mut prefix = PathBuf::new();
    let mut directory = None;
    for component in path.components() {
        ensure!(component != Component::ParentDir, "non-normalized path");
        prefix.push(component);
        if matches!(component, Component::Prefix(_)) {
            continue;
        }
        match fs::symlink_metadata(&prefix) {
            Ok(metadata) if metadata.is_dir() => directory = Some(metadata),
            Ok(_) => bail!("registered path has a symlink or non-directory component"),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error).context("cannot inspect registered path"),
        }
    }
    Ok(directory)
}

fn birth(path: &Path) -> Result<DateTime<Utc>> {
    Ok(ordinary_directory(path)?
        .context("registered directory is absent")?
        .created()
        .context("filesystem cannot confirm directory birth time")?
        .into())
}

tokio::task_local! {
    // Scoped to the synchronous spawn_blocking closure. All nested evidence
    // checks, including old-Git inventory fallback, share the same deadline.
    static GIT_DEADLINE: std::time::Instant;
}

pub(crate) fn with_git_budget<T>(budget: std::time::Duration, check: impl FnOnce() -> T) -> T {
    GIT_DEADLINE.sync_scope(std::time::Instant::now() + budget, check)
}

pub(crate) fn run_git(path: &Path, args: &[&str]) -> Result<std::process::Output> {
    let mut command = Command::new("git");
    command.current_dir(path).args(args);
    // Repository discovery must be relative to the registered workspace,
    // not to a Git context inherited from the launcher.
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().starts_with("GIT_") {
            command.env_remove(name);
        }
    }
    command.env("GIT_OPTIONAL_LOCKS", "0").env("LC_ALL", "C");
    let Ok(deadline) = GIT_DEADLINE.try_with(|deadline| *deadline) else {
        return Ok(command.output()?);
    };
    let remaining = deadline.saturating_duration_since(std::time::Instant::now());
    if remaining.is_zero() {
        return Err(io::Error::from(io::ErrorKind::TimedOut).into());
    }
    tokio::runtime::Handle::current().block_on(async {
        let mut command = tokio::process::Command::from(command);
        command
            .kill_on_drop(true)
            .env("GIT_TERMINAL_PROMPT", "0")
            .stdin(std::process::Stdio::null());
        Ok(tokio::time::timeout(remaining, command.output())
            .await
            .map_err(|_| io::Error::from(io::ErrorKind::TimedOut))??)
    })
}

fn git(path: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let output = run_git(path, args)?;
    ensure!(
        output.status.success() && output.stderr.is_empty(),
        "fresh git {} could not be verified",
        args.join(" ")
    );
    Ok(output.stdout)
}

fn git_path(path: &Path, key: &str) -> Result<PathBuf> {
    let bytes = git(path, &["rev-parse", "--path-format=absolute", key])?;
    let text = std::str::from_utf8(&bytes)?;
    let path = PathBuf::from(text.strip_suffix('\n').context("incomplete Git path")?);
    ensure!(path.is_absolute(), "Git path is not absolute");
    Ok(path)
}

fn validate_layout(common_dir: &Path, git_dir: &Path) -> Result<()> {
    ensure!(
        git_dir.parent() == Some(common_dir.join("worktrees").as_path())
            && git_dir.file_name().is_some(),
        "registered Git metadata is not a linked worktree of this repository"
    );
    Ok(())
}

/// New registrations only. Never mint a marker to resolve a historical
/// registration or a mismatched generation. An existing marker is a conflict,
/// not something a concurrent or restarted registration may overwrite.
pub(crate) fn capture_generation(
    checkout: &Path,
    common_dir: &Path,
    git_dir: &Path,
) -> Result<WorktreeGeneration> {
    validate_layout(common_dir, git_dir)?;
    let checkout_birth = birth(checkout)?;
    let repository_birth = birth(common_dir)?;
    ensure!(
        ordinary_directory(git_dir)?.is_some()
            && git_path(checkout, "--git-dir")? == git_dir
            && git_path(checkout, "--git-common-dir")? == common_dir,
        "linked worktree changed during registration"
    );
    let token = uuid::Uuid::new_v4().simple().to_string();
    let staging = git_dir.join(format!("{MARKER}.{token}"));
    let result = (|| -> Result<()> {
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&staging)?;
        file.write_all(token.as_bytes())?;
        file.sync_all()?;
        fs::hard_link(&staging, git_dir.join(MARKER))
            .context("cannot publish worktree generation marker (possibly already registered)")?;
        Ok(())
    })();
    let _ = fs::remove_file(&staging);
    result?;
    #[cfg(unix)]
    File::open(git_dir)?.sync_all()?;
    Ok(WorktreeGeneration {
        token,
        checkout_birth,
        repository_birth,
    })
}

fn registered_layout<'a>(
    workspace: &WorkspaceEntry,
    root: &'a ExecutionRootEntry,
) -> Result<(&'a WorktreeArtifactMetadata, &'a Path, &'a Path)> {
    ensure!(
        root.workspace_id == workspace.workspace_id
            && root.root_kind == WorkspaceProjectionKind::GitWorktreeRoot
            && root.filesystem_path != workspace.workspace_anchor,
        "not a linked root in the registered workspace"
    );
    let worktree = root
        .worktree
        .as_ref()
        .context("missing worktree registration")?;
    let common = worktree
        .git_common_dir
        .as_deref()
        .context("unknown repository identity")?;
    let admin = worktree
        .git_dir
        .as_deref()
        .context("unknown linked worktree Git directory")?;
    validate_layout(common, admin)?;
    ensure!(
        ordinary_directory(&workspace.workspace_anchor)?.is_some()
            && ordinary_directory(common)?.is_some()
            && git_path(&workspace.workspace_anchor, "--show-toplevel")?
                == workspace.workspace_anchor
            && git_path(&workspace.workspace_anchor, "--git-common-dir")? == common,
        "registered repository is unavailable or changed"
    );
    Ok((worktree, common, admin))
}

fn registered_repository<'a>(
    workspace: &WorkspaceEntry,
    root: &'a ExecutionRootEntry,
) -> Result<(&'a WorktreeArtifactMetadata, &'a Path, &'a Path)> {
    let (worktree, common, admin) = registered_layout(workspace, root)?;
    if let Some(generation) = &worktree.generation {
        ensure!(
            birth(common)? == generation.repository_birth,
            "registered repository generation has changed"
        );
    }
    Ok((worktree, common, admin))
}

/// Pin directory identities across the projection switch and cleanup lease.
/// A durable intent cannot reconstruct these handles after interruption.
#[derive(PartialEq)]
pub(super) struct CurrentCheckout {
    repository: same_file::Handle,
    checkout: same_file::Handle,
    admin: same_file::Handle,
}

impl CurrentCheckout {
    pub(super) fn inspect(workspace: &WorkspaceEntry, root: &ExecutionRootEntry) -> Result<Self> {
        let (_, common, admin) = registered_layout(workspace, root)?;
        let path = &root.filesystem_path;
        ensure!(ordinary_directory(path)?.is_some() && ordinary_directory(admin)?.is_some());
        let current = Self {
            repository: same_file::Handle::from_path(common)?,
            checkout: same_file::Handle::from_path(path)?,
            admin: same_file::Handle::from_path(admin)?,
        };
        let backlink = admin.join("gitdir");
        ensure!(
            fs::symlink_metadata(path.join(".git"))?.is_file()
                && fs::symlink_metadata(&backlink)?.is_file()
                && git_path(path, "--show-toplevel")? == *path
                && git_path(path, "--git-dir")? == admin
                && git_path(path, "--git-common-dir")? == common
                && inventory_contains(workspace, path, admin)?,
            "linked checkout identity changed"
        );
        let mut target = String::new();
        File::open(backlink)?
            .take(65536)
            .read_to_string(&mut target)?;
        let target = admin.join(
            target
                .strip_suffix('\n')
                .context("incomplete Git backlink")?,
        );
        ensure!(
            target.canonicalize()? == path.join(".git"),
            "invalid Git backlink"
        );
        Ok(current)
    }

    /// Only after successful Git removal during this invocation. Never
    /// substitute this for double absence on a previously missing path.
    pub(super) fn archive_removed(
        self,
        db: &crate::runtime_db::RuntimeDb,
        workspace: &WorkspaceEntry,
        intent: &ExecutionRootEntry,
    ) -> Result<()> {
        let (tree, common, admin) = registered_layout(workspace, intent)?;
        ensure!(
            tree.removal_intent
                .as_deref()
                .is_some_and(|id| id.starts_with("explicit:"))
                && self.repository == same_file::Handle::from_path(common)?
                && !inventory_contains(workspace, &intent.filesystem_path, admin)?
                && ordinary_directory(admin)?.is_none()
                && path_is_absent(intent)?,
            "explicit removal could not be confirmed"
        );
        db.execution_root_entries()
            .archive_worktree_if_current_with_task(intent, None)
    }
}

fn inventory_contains(workspace: &WorkspaceEntry, path: &Path, admin: &Path) -> Result<bool> {
    let output = run_git(
        &workspace.workspace_anchor,
        &["worktree", "list", "--porcelain", "-z"],
    )?;
    if output.status.code() == Some(129)
        && output.stdout.is_empty()
        && output.stderr.starts_with(b"error: unknown switch `z'\n")
    {
        return legacy_inventory_contains(workspace, path, admin);
    }
    ensure!(
        output.status.success() && output.stderr.is_empty(),
        "fresh Git worktree inventory could not be verified"
    );
    let inventory = output.stdout;
    ensure!(
        inventory.ends_with(b"\0\0"),
        "incomplete Git worktree inventory"
    );
    let mut saw_workspace = false;
    let mut found = false;
    for field in inventory.split(|byte| *byte == 0) {
        let Some(raw) = field.strip_prefix(b"worktree ") else {
            continue;
        };
        let listed = Path::new(std::str::from_utf8(raw)?);
        ensure!(listed.is_absolute(), "unexpected Git worktree path");
        saw_workspace |= listed == workspace.workspace_anchor;
        found |= listed == path;
    }
    ensure!(
        saw_workspace,
        "registered workspace absent from Git inventory"
    );
    Ok(found)
}

fn legacy_inventory_contains(
    workspace: &WorkspaceEntry,
    path: &Path,
    admin: &Path,
) -> Result<bool> {
    // Older Git prints worktree paths as raw bytes. Only search for
    // single-line UTF-8 paths that cannot be confused with quoted output.
    let plain_path = |path: &Path| {
        path.to_str().is_some_and(|text| {
            text.bytes()
                .all(|byte| !byte.is_ascii_control() && !matches!(byte, b'\\' | b'"'))
        })
    };
    ensure!(
        plain_path(&workspace.workspace_anchor) && plain_path(path),
        "legacy Git cannot unambiguously report the registered path"
    );
    let inventory = git(
        &workspace.workspace_anchor,
        &["worktree", "list", "--porcelain"],
    )?;
    ensure!(
        inventory.ends_with(b"\n\n"),
        "incomplete Git worktree inventory"
    );
    let mut fields = inventory.split(|byte| *byte == b'\n');
    let anchor = workspace.workspace_anchor.as_os_str().as_encoded_bytes();
    ensure!(
        fields
            .next()
            .and_then(|field| field.strip_prefix(b"worktree "))
            == Some(anchor),
        "registered workspace absent from Git inventory"
    );
    let target = path.as_os_str().as_encoded_bytes();
    let mut found = false;
    for raw in fields.filter_map(|field| field.strip_prefix(b"worktree ")) {
        ensure!(
            !raw.starts_with(b"\""),
            "legacy Git returned an ambiguous quoted worktree path"
        );
        found |= raw == target;
    }
    if found && ordinary_directory(admin)?.is_some() && ordinary_directory(path)?.is_some() {
        // A newline in another checkout's path could produce a spurious
        // matching line. A live match also needs the exact Git backlink.
        let gitdir = admin.join("gitdir");
        let expected = path.join(".git");
        let expected = expected.as_os_str().as_encoded_bytes();
        ensure!(
            fs::symlink_metadata(&gitdir)?.is_file(),
            "invalid Git backlink"
        );
        let mut backlink = Vec::new();
        File::open(gitdir)?
            .take(expected.len() as u64 + 2)
            .read_to_end(&mut backlink)?;
        ensure!(
            backlink.strip_suffix(b"\n") == Some(expected),
            "legacy Git worktree backlink did not match"
        );
    }
    Ok(found)
}

pub(crate) fn has_legacy_removal_intent(worktree: &WorktreeArtifactMetadata) -> bool {
    worktree.removal_intent.is_none()
        && worktree
            .last_cleanup
            .as_ref()
            .is_some_and(|evidence| evidence.status == crate::deletion::WORKTREE_REMOVAL_INTENT)
}

pub(crate) fn path_is_absent(root: &ExecutionRootEntry) -> Result<bool> {
    Ok(ordinary_directory(&root.filesystem_path)?.is_none())
}

/// Read from the trusted anchor, not an arbitrary replacement checkout.
pub(crate) fn checkout_mismatch(
    workspace: &WorkspaceEntry,
    root: &ExecutionRootEntry,
) -> Result<Option<serde_json::Value>> {
    let Some(tree) = root.worktree.as_ref() else {
        return Ok(None);
    };
    let inventory = git(
        &workspace.workspace_anchor,
        &["worktree", "list", "--porcelain"],
    )?;
    let mut records =
        super::workspace_control::parse_git_worktree_records(std::str::from_utf8(&inventory)?)?
            .into_iter()
            .filter(|record| record.path == root.filesystem_path);
    let live = records
        .next()
        .context("registered checkout missing from Git inventory")?;
    ensure!(records.next().is_none(), "ambiguous Git worktree inventory");
    let difference = if tree.branch_ref != live.branch_ref || tree.detached != live.detached {
        serde_json::json!({"field": "branch_or_detachment"})
    } else if let Some(generation) = &tree.generation {
        let (_, _, admin) = registered_repository(workspace, root)?;
        let checkout_birth = birth(&root.filesystem_path)?;
        if checkout_birth != generation.checkout_birth {
            serde_json::json!({"field": "checkout_birth", "registered": generation.checkout_birth, "live": checkout_birth})
        } else {
            // Resolve the link from the anchor; don't run Git in a replacement.
            let link = root.filesystem_path.join(".git");
            ensure!(fs::symlink_metadata(&link)?.is_file(), "invalid Git link");
            let bytes = git(
                &workspace.workspace_anchor,
                &[
                    "rev-parse",
                    "--resolve-git-dir",
                    link.to_str().context("non-UTF-8 Git link")?,
                ],
            )?;
            let live_admin = Path::new(
                std::str::from_utf8(&bytes)?
                    .strip_suffix('\n')
                    .context("incomplete Git path")?,
            );
            ensure!(live_admin.is_absolute(), "Git path is not absolute");
            if live_admin != admin {
                serde_json::json!({"field": "git_dir", "registered": admin, "live": live_admin})
            } else {
                ensure!(
                    ordinary_directory(admin)?.is_some(),
                    "missing Git directory"
                );
                let token = read_generation_marker(admin)?;
                if token == generation.token {
                    // HEAD can legitimately advance within the same checkout.
                    return Ok(None);
                }
                ensure!(
                    token.len() == 32 && token.bytes().all(|b| b.is_ascii_hexdigit()),
                    "invalid generation token"
                );
                serde_json::json!({"field": "generation_marker", "registered": generation.token, "live": token})
            }
        }
    } else {
        return Ok(None);
    };
    Ok(Some(serde_json::json!({
        "source": "git worktree list --porcelain",
        "difference": difference,
        "registered": {"branch_ref": tree.branch_ref, "detached": tree.detached, "head": tree.head_commit},
        "live": {"branch_ref": live.branch_ref, "detached": live.detached, "head": live.head},
    })))
}

/// Registry retirement only. Lack of generation evidence can never authorize
/// physical removal, even when every known repository agrees on absence.
pub(crate) fn require_legacy_absence(
    workspaces: &[WorkspaceEntry],
    root: &ExecutionRootEntry,
) -> Result<()> {
    ensure!(
        path_is_absent(root)?
            && workspaces
                .iter()
                .any(|workspace| workspace.workspace_id == root.workspace_id
                    && workspace.workspace_kind.as_deref() != Some("agent_home")),
        "legacy path is not absent"
    );
    if let Some(tree) = &root.worktree {
        ensure!(
            tree.generation.is_none()
                && tree.removal_intent.is_none()
                && !has_legacy_removal_intent(tree),
            "incomplete generation or removal intent"
        );
        if let Some(admin) = &tree.git_dir {
            ensure!(
                ordinary_directory(admin)?.is_none(),
                "worktree administration still exists"
            );
        }
    }
    for workspace in workspaces {
        if workspace.workspace_kind.as_deref() == Some("agent_home") {
            continue;
        }
        ensure!(
            !inventory_contains(workspace, &root.filesystem_path, &root.filesystem_path)?,
            "a Git inventory still lists this checkout"
        );
    }
    ensure!(
        path_is_absent(root)?,
        "registered path reappeared during inspection"
    );
    Ok(())
}

pub(crate) const REPOSITORY_IDENTITY_UNPROVEN: &str =
    "the original repository identity was not recorded and cannot be verified from paths";

pub(crate) fn has_registered_repository_identity(root: &ExecutionRootEntry) -> bool {
    root.worktree
        .as_ref()
        .is_some_and(|tree| tree.generation.is_some() && tree.git_common_dir.is_some())
}

pub(crate) fn require_double_absent(
    workspace: &WorkspaceEntry,
    root: &ExecutionRootEntry,
) -> Result<()> {
    ensure!(
        has_registered_repository_identity(root),
        "{REPOSITORY_IDENTITY_UNPROVEN}"
    );
    ensure!(
        ordinary_directory(&root.filesystem_path)?.is_none(),
        "a directory entry still exists at the registered path"
    );
    let (worktree, _, admin) = registered_repository(workspace, root)?;
    ensure!(
        !has_legacy_removal_intent(worktree),
        "historical removal intent has no generation evidence"
    );
    if let Some(intent) = &worktree.removal_intent {
        ensure!(
            worktree
                .generation
                .as_ref()
                .is_some_and(|generation| &generation.token == intent),
            "removal intent generation mismatch"
        );
    }
    ensure!(
        !inventory_contains(workspace, &root.filesystem_path, admin)?
            && ordinary_directory(admin)?.is_none(),
        "Git still knows the registered path or administrative directory"
    );
    // Recheck the filesystem side after reading the Git inventory.
    ensure!(
        ordinary_directory(&root.filesystem_path)?.is_none(),
        "registered path reappeared during inspection"
    );
    Ok(())
}

pub(crate) fn verify_live_generation(
    workspace: &WorkspaceEntry,
    root: &ExecutionRootEntry,
) -> Result<()> {
    let (worktree, common, admin) = registered_repository(workspace, root)?;
    let generation = worktree
        .generation
        .as_ref()
        .context("worktree generation is unknown")?;
    ensure!(
        !has_legacy_removal_intent(worktree),
        "historical removal intent has no generation evidence"
    );
    ensure!(
        birth(&root.filesystem_path)? == generation.checkout_birth
            && ordinary_directory(admin)?.is_some()
            && git_path(&root.filesystem_path, "--git-dir")? == admin
            && git_path(&root.filesystem_path, "--git-common-dir")? == common
            && inventory_contains(workspace, &root.filesystem_path, admin)?,
        "registered worktree did not match the live Git generation"
    );
    ensure!(
        read_generation_marker(admin)? == generation.token,
        "worktree generation marker changed"
    );
    Ok(())
}

fn read_generation_marker(admin: &Path) -> Result<String> {
    let marker = admin.join(MARKER);
    ensure!(
        fs::symlink_metadata(&marker)?.is_file(),
        "invalid generation marker"
    );
    let mut token = String::new();
    File::open(marker)?.take(33).read_to_string(&mut token)?;
    Ok(token)
}

/// Caller holds the root's cleanup lease across preparation, Git, and commit.
pub(crate) fn prepare_physical_removal(
    db: &crate::runtime_db::RuntimeDb,
    workspace: &WorkspaceEntry,
    root: &ExecutionRootEntry,
    deletion_job: bool,
) -> Result<ExecutionRootEntry> {
    prepare_physical_removal_with_task(db, workspace, root, deletion_job, None)
}

pub(super) fn prepare_physical_removal_with_task(
    db: &crate::runtime_db::RuntimeDb,
    workspace: &WorkspaceEntry,
    root: &ExecutionRootEntry,
    deletion_job: bool,
    finishing_task: Option<crate::runtime_db::repositories::WorktreeCleanupTask<'_>>,
) -> Result<ExecutionRootEntry> {
    verify_live_generation(workspace, root)?;
    let intent = db
        .execution_root_entries()
        .begin_worktree_removal_with_task(root, deletion_job, finishing_task)?;
    verify_live_generation(workspace, &intent)?;
    Ok(intent)
}

pub(crate) fn archive_absent(
    db: &crate::runtime_db::RuntimeDb,
    workspace: &WorkspaceEntry,
    root: &ExecutionRootEntry,
) -> Result<()> {
    archive_absent_with_task(db, workspace, root, None)
}

pub(super) fn archive_absent_with_task(
    db: &crate::runtime_db::RuntimeDb,
    workspace: &WorkspaceEntry,
    root: &ExecutionRootEntry,
    finishing_task: Option<crate::runtime_db::repositories::WorktreeCleanupTask<'_>>,
) -> Result<()> {
    require_double_absent(workspace, root)?;
    db.execution_root_entries()
        .archive_worktree_if_current_with_task(root, finishing_task)
}

#[cfg(all(test, holon_lib_test_shard = "a"))]
mod tests {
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
}
