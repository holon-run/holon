//! Fresh filesystem and Git evidence. No database or occupancy decisions live here.

use crate::system::WorkspaceProjectionKind;
use crate::types::{ExecutionRootEntry, WorkspaceEntry};
use anyhow::{bail, ensure, Context, Result};
use chrono::{DateTime, Utc};
use holon_domain::{WorktreeArtifactMetadata, WorktreeGeneration};
use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::Command;

const MARKER: &str = "holon-worktree-generation";

/// Check each path component without following links. An inaccessible or
/// replaced ancestor must not look like a missing leaf.
pub(crate) fn ordinary_directory(path: &Path) -> Result<Option<fs::Metadata>> {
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
    #[cfg(test)]
    test_hooks::record(path, args);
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
    pub(super) fn archive_removed_with_real_references(
        self,
        db: &crate::runtime_db::RuntimeDb,
        workspace: &WorkspaceEntry,
        intent: &ExecutionRootEntry,
        live_executions: &[super::workspace::WorkspaceExecutionObservation],
        allowance: super::workspace::WorktreeCleanupAllowance<'_>,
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
            .archive_worktree_if_current_with_real_references(
                intent,
                None,
                live_executions,
                Some(allowance),
            )
    }
}

fn plain_path(path: &Path) -> bool {
    path.to_str().is_some_and(|text| {
        text.bytes()
            .all(|byte| !byte.is_ascii_control() && !matches!(byte, b'\\' | b'"'))
    })
}

fn verify_legacy_backlink(path: &Path, admin: &Path) -> Result<()> {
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
    Ok(())
}

fn is_unknown_porcelain_z_error(output: &std::process::Output) -> bool {
    output.status.code() == Some(129)
        && output.stdout.is_empty()
        && output.stderr.starts_with(b"error: unknown switch `z'\n")
}

fn parse_nul_worktree_inventory(
    workspace: &WorkspaceEntry,
    output: std::process::Output,
) -> Result<HashSet<PathBuf>> {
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
    let mut listed_paths = HashSet::new();
    for field in inventory.split(|byte| *byte == 0) {
        let Some(raw) = field.strip_prefix(b"worktree ") else {
            continue;
        };
        let listed = Path::new(std::str::from_utf8(raw)?);
        ensure!(listed.is_absolute(), "unexpected Git worktree path");
        saw_workspace |= listed == workspace.workspace_anchor;
        listed_paths.insert(listed.to_path_buf());
    }
    ensure!(
        saw_workspace,
        "registered workspace absent from Git inventory"
    );
    Ok(listed_paths)
}

fn fetch_legacy_worktree_inventory(workspace: &WorkspaceEntry) -> Result<HashSet<Vec<u8>>> {
    ensure!(
        plain_path(&workspace.workspace_anchor),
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
    let mut listed_paths = HashSet::new();
    listed_paths.insert(anchor.to_vec());
    for raw in fields.filter_map(|field| field.strip_prefix(b"worktree ")) {
        ensure!(
            !raw.starts_with(b"\""),
            "legacy Git returned an ambiguous quoted worktree path"
        );
        listed_paths.insert(raw.to_vec());
    }
    Ok(listed_paths)
}

fn inventory_contains(workspace: &WorkspaceEntry, path: &Path, admin: &Path) -> Result<bool> {
    let output = run_git(
        &workspace.workspace_anchor,
        &["worktree", "list", "--porcelain", "-z"],
    )?;
    if is_unknown_porcelain_z_error(&output) {
        return legacy_inventory_contains(workspace, path, admin);
    }
    let listed_paths = parse_nul_worktree_inventory(workspace, output)?;
    Ok(listed_paths.contains(path))
}

fn legacy_inventory_contains(
    workspace: &WorkspaceEntry,
    path: &Path,
    admin: &Path,
) -> Result<bool> {
    // Older Git prints worktree paths as raw bytes. Only search for
    // single-line UTF-8 paths that cannot be confused with quoted output.
    ensure!(
        plain_path(&workspace.workspace_anchor) && plain_path(path),
        "legacy Git cannot unambiguously report the registered path"
    );
    let listed_paths = fetch_legacy_worktree_inventory(workspace)?;
    let found = listed_paths.contains(path.as_os_str().as_encoded_bytes());
    if found && ordinary_directory(admin)?.is_some() && ordinary_directory(path)?.is_some() {
        verify_legacy_backlink(path, admin)?;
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
    let records =
        super::workspace_control::parse_git_worktree_records(std::str::from_utf8(&inventory)?)?;
    checkout_mismatch_from_records(workspace, root, tree, &records, |workspace, root| {
        registered_repository(workspace, root)
    })
}

fn checkout_mismatch_from_records<'a, F>(
    workspace: &WorkspaceEntry,
    root: &'a ExecutionRootEntry,
    tree: &'a WorktreeArtifactMetadata,
    records: &[super::workspace_control::GitWorktreeRecord],
    resolve_repository: F,
) -> Result<Option<serde_json::Value>>
where
    F: FnOnce(
        &WorkspaceEntry,
        &'a ExecutionRootEntry,
    ) -> Result<(&'a WorktreeArtifactMetadata, &'a Path, &'a Path)>,
{
    let mut matching = records
        .iter()
        .filter(|record| record.path == root.filesystem_path);
    let live = matching
        .next()
        .context("registered checkout missing from Git inventory")?;
    ensure!(
        matching.next().is_none(),
        "ambiguous Git worktree inventory"
    );
    let difference = if tree.branch_ref != live.branch_ref || tree.detached != live.detached {
        serde_json::json!({"field": "branch_or_detachment"})
    } else if let Some(generation) = &tree.generation {
        let (_, _, admin) = resolve_repository(workspace, root)?;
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

pub(crate) fn inventory_lists_registered_root(
    workspace: &WorkspaceEntry,
    root: &ExecutionRootEntry,
) -> Result<bool> {
    let admin = root
        .worktree
        .as_ref()
        .and_then(|tree| tree.git_dir.as_deref())
        .unwrap_or(&root.filesystem_path);
    inventory_contains(workspace, &root.filesystem_path, admin)
}

pub(crate) fn verify_live_generation_without_inventory(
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
        fs::symlink_metadata(root.filesystem_path.join(".git"))
            .map(|metadata| metadata.is_file())
            .unwrap_or(false),
        "linked worktree .git metadata link is missing or replaced"
    );
    ensure!(
        birth(&root.filesystem_path)? == generation.checkout_birth
            && ordinary_directory(admin)?.is_some()
            && git_path(&root.filesystem_path, "--git-dir")? == admin
            && git_path(&root.filesystem_path, "--git-common-dir")? == common,
        "registered worktree did not match the live Git generation"
    );
    ensure!(
        read_generation_marker(admin)? == generation.token,
        "worktree generation marker changed"
    );
    Ok(())
}

pub(crate) fn verify_live_generation(
    workspace: &WorkspaceEntry,
    root: &ExecutionRootEntry,
) -> Result<()> {
    verify_live_generation_without_inventory(workspace, root)?;
    let (_, _, admin) = registered_repository(workspace, root)?;
    ensure!(
        inventory_contains(workspace, &root.filesystem_path, admin)?,
        "registered worktree is missing from live Git inventory"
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

pub(super) fn prepare_physical_removal_with_task_real_references(
    db: &crate::runtime_db::RuntimeDb,
    workspace: &WorkspaceEntry,
    root: &ExecutionRootEntry,
    deletion_job: bool,
    finishing_task: Option<crate::runtime_db::repositories::WorktreeCleanupTask<'_>>,
    live_executions: &[super::workspace::WorkspaceExecutionObservation],
) -> Result<ExecutionRootEntry> {
    verify_live_generation(workspace, root)?;
    let intent = db
        .execution_root_entries()
        .begin_worktree_removal_with_task_real_references(
            root,
            deletion_job,
            finishing_task,
            live_executions,
        )?;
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

pub(super) fn archive_absent_with_task_real_references(
    db: &crate::runtime_db::RuntimeDb,
    workspace: &WorkspaceEntry,
    root: &ExecutionRootEntry,
    finishing_task: Option<crate::runtime_db::repositories::WorktreeCleanupTask<'_>>,
    live_executions: &[super::workspace::WorkspaceExecutionObservation],
) -> Result<()> {
    require_double_absent(workspace, root)?;
    db.execution_root_entries()
        .archive_worktree_if_current_with_real_references(
            root,
            finishing_task,
            live_executions,
            None,
        )
}

pub(super) fn archive_absent_explicit_real_references(
    db: &crate::runtime_db::RuntimeDb,
    workspace: &WorkspaceEntry,
    root: &ExecutionRootEntry,
    live_executions: &[super::workspace::WorkspaceExecutionObservation],
    allowance: super::workspace::WorktreeCleanupAllowance<'_>,
) -> Result<()> {
    require_double_absent(workspace, root)?;
    db.execution_root_entries()
        .archive_worktree_if_current_with_real_references(
            root,
            None,
            live_executions,
            Some(allowance),
        )
}

#[derive(PartialEq, Eq)]
struct DirIdentity {
    path: PathBuf,
    handle: same_file::Handle,
    birth: Option<DateTime<Utc>>,
}

impl DirIdentity {
    fn capture(path: &Path) -> Result<Self> {
        let meta =
            ordinary_directory(path)?.context("registered repository is unavailable or changed")?;
        let handle = same_file::Handle::from_path(path)?;
        let birth = meta.created().ok().map(DateTime::<Utc>::from);
        Ok(Self {
            path: path.to_path_buf(),
            handle,
            birth,
        })
    }
}

#[derive(PartialEq, Eq)]
enum CommonDirRef {
    Absent,
    File {
        handle: same_file::Handle,
        contents: Vec<u8>,
    },
}

#[derive(PartialEq, Eq)]
enum DotGitIdentity {
    Absent,
    Directory {
        dir: DirIdentity,
        commondir_ref: CommonDirRef,
    },
    GitFile {
        file_handle: same_file::Handle,
        file_contents: Vec<u8>,
        git_dir: DirIdentity,
        commondir_ref: CommonDirRef,
    },
}

/// Pinned live repository identity (anchor, `.git` dir or gitfile, linked
/// gitdir, `commondir` pointer, and resolved Git common dir). Captured before
/// Git queries, confirmed against `git --git-common-dir`, re-checked after
/// queries, and re-verified on every preview cache reuse without extra Git
/// subprocesses.
#[derive(PartialEq, Eq)]
struct RepositoryIdentitySnapshot {
    anchor: DirIdentity,
    dot_git: DotGitIdentity,
    common_dir: DirIdentity,
}

fn read_bounded_ordinary_file(path: &Path) -> Result<(same_file::Handle, Vec<u8>)> {
    let meta = fs::symlink_metadata(path)?;
    ensure!(
        meta.is_file(),
        "registered repository metadata is not an ordinary file"
    );
    let file = File::open(path)?;
    let mut contents = Vec::new();
    (&file).take(65537).read_to_end(&mut contents)?;
    ensure!(
        contents.len() <= 65536,
        "registered repository metadata file is too large"
    );
    let handle = same_file::Handle::from_file(file)?;
    ensure!(
        same_file::Handle::from_path(path)? == handle,
        "registered repository metadata changed during inspection"
    );
    Ok((handle, contents))
}

fn resolve_ordinary_dir(base: &Path, target: &Path) -> Result<PathBuf> {
    let mut resolved = if target.is_absolute() {
        PathBuf::new()
    } else {
        base.to_path_buf()
    };
    for component in target.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                ensure!(
                    resolved.pop(),
                    "registered Git metadata path escapes filesystem root"
                );
            }
            Component::RootDir | Component::Prefix(_) | Component::Normal(_) => {
                resolved.push(component);
            }
        }
    }
    ensure!(
        ordinary_directory(&resolved)?.is_some(),
        "registered repository is unavailable or changed"
    );
    Ok(resolved)
}

fn parse_gitfile_target(anchor: &Path, contents: &[u8]) -> Result<PathBuf> {
    let text = std::str::from_utf8(contents).context("non-UTF-8 gitfile")?;
    let trimmed = text.trim_end_matches(['\r', '\n']);
    let raw_target = trimmed
        .strip_prefix("gitdir: ")
        .context("invalid gitfile format")?;
    ensure!(!raw_target.is_empty(), "empty gitdir in gitfile");
    resolve_ordinary_dir(anchor, Path::new(raw_target))
}

fn capture_commondir(git_dir: &Path) -> Result<(CommonDirRef, DirIdentity)> {
    let commondir_path = git_dir.join("commondir");
    match fs::symlink_metadata(&commondir_path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            Ok((CommonDirRef::Absent, DirIdentity::capture(git_dir)?))
        }
        Ok(meta) if meta.is_file() => {
            let (handle, contents) = read_bounded_ordinary_file(&commondir_path)?;
            let text = std::str::from_utf8(&contents).context("non-UTF-8 commondir file")?;
            let raw_target = text.trim_end_matches(['\r', '\n']);
            ensure!(!raw_target.is_empty(), "empty commondir file");
            let common_path = resolve_ordinary_dir(git_dir, Path::new(raw_target))?;
            Ok((
                CommonDirRef::File { handle, contents },
                DirIdentity::capture(&common_path)?,
            ))
        }
        Ok(_) => bail!("registered repository commondir is not an ordinary file"),
        Err(error) => Err(error).context("cannot inspect registered repository commondir"),
    }
}

impl RepositoryIdentitySnapshot {
    fn capture_before_git(anchor: &Path) -> Result<Self> {
        let anchor_dir = DirIdentity::capture(anchor)?;
        let dot_git_path = anchor.join(".git");
        match fs::symlink_metadata(&dot_git_path) {
            Ok(meta) if meta.is_dir() => {
                let dir = DirIdentity::capture(&dot_git_path)?;
                let (commondir_ref, common_dir) = capture_commondir(&dot_git_path)?;
                Ok(Self {
                    anchor: anchor_dir,
                    dot_git: DotGitIdentity::Directory { dir, commondir_ref },
                    common_dir,
                })
            }
            Ok(meta) if meta.is_file() => {
                let (file_handle, file_contents) = read_bounded_ordinary_file(&dot_git_path)?;
                let git_dir_path = parse_gitfile_target(anchor, &file_contents)?;
                let git_dir = DirIdentity::capture(&git_dir_path)?;
                let (commondir_ref, common_dir) = capture_commondir(&git_dir_path)?;
                Ok(Self {
                    anchor: anchor_dir,
                    dot_git: DotGitIdentity::GitFile {
                        file_handle,
                        file_contents,
                        git_dir,
                        commondir_ref,
                    },
                    common_dir,
                })
            }
            Ok(_) => bail!("registered repository .git entry is not a directory or gitfile"),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let git_common_dir = git_path(anchor, "--git-common-dir")?;
                let common_dir = DirIdentity::capture(&git_common_dir)?;
                ensure!(
                    matches!(fs::symlink_metadata(&dot_git_path), Err(ref err) if err.kind() == io::ErrorKind::NotFound),
                    "registered repository is unavailable or changed"
                );
                ensure!(
                    DirIdentity::capture(anchor)? == anchor_dir,
                    "registered repository is unavailable or changed"
                );
                Ok(Self {
                    anchor: anchor_dir,
                    dot_git: DotGitIdentity::Absent,
                    common_dir,
                })
            }
            Err(error) => Err(error).context("cannot inspect registered repository .git entry"),
        }
    }

    fn verify_live(&self, anchor: &Path) -> Result<()> {
        let live_anchor = DirIdentity::capture(anchor)?;
        ensure!(
            live_anchor == self.anchor,
            "registered repository is unavailable or changed"
        );
        let dot_git_path = anchor.join(".git");
        let (live_dot_git, live_common_dir) = match &self.dot_git {
            DotGitIdentity::Absent => {
                match fs::symlink_metadata(&dot_git_path) {
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    _ => bail!("registered repository is unavailable or changed"),
                }
                (
                    DotGitIdentity::Absent,
                    DirIdentity::capture(&self.common_dir.path)?,
                )
            }
            DotGitIdentity::Directory { .. } => {
                let meta = fs::symlink_metadata(&dot_git_path)
                    .context("cannot inspect registered repository .git entry")?;
                ensure!(
                    meta.is_dir(),
                    "registered repository is unavailable or changed"
                );
                let dir = DirIdentity::capture(&dot_git_path)?;
                let (commondir_ref, common_dir) = capture_commondir(&dot_git_path)?;
                (DotGitIdentity::Directory { dir, commondir_ref }, common_dir)
            }
            DotGitIdentity::GitFile { .. } => {
                let meta = fs::symlink_metadata(&dot_git_path)
                    .context("cannot inspect registered repository .git entry")?;
                ensure!(
                    meta.is_file(),
                    "registered repository is unavailable or changed"
                );
                let (file_handle, file_contents) = read_bounded_ordinary_file(&dot_git_path)?;
                let git_dir_path = parse_gitfile_target(anchor, &file_contents)?;
                let git_dir = DirIdentity::capture(&git_dir_path)?;
                let (commondir_ref, common_dir) = capture_commondir(&git_dir_path)?;
                (
                    DotGitIdentity::GitFile {
                        file_handle,
                        file_contents,
                        git_dir,
                        commondir_ref,
                    },
                    common_dir,
                )
            }
        };
        ensure!(
            live_dot_git == self.dot_git && live_common_dir == self.common_dir,
            "registered repository is unavailable or changed"
        );
        Ok(())
    }
}

struct CachedAnchorIdentity {
    identity: RepositoryIdentitySnapshot,
    git_common_dir: PathBuf,
}

struct CachedWorktreeInventory {
    identity: RepositoryIdentitySnapshot,
    kind: CachedWorktreeInventoryKind,
}

enum CachedWorktreeInventoryKind {
    NulDelimited(HashSet<PathBuf>),
    LegacyLineDelimited(HashSet<Vec<u8>>),
}

struct CachedPorcelainRecords {
    identity: RepositoryIdentitySnapshot,
    records: Vec<super::workspace_control::GitWorktreeRecord>,
}

/// Request-scoped read-only Git inventory cache for `workspace reconcile`
/// preview only. Never shared across requests and never used on `--apply`.
pub(crate) struct PreviewWorktreeEvidence {
    supports_porcelain_z: Option<bool>,
    anchor_identities: HashMap<PathBuf, std::result::Result<CachedAnchorIdentity, String>>,
    worktree_inventories: HashMap<PathBuf, std::result::Result<CachedWorktreeInventory, String>>,
    porcelain_records: HashMap<PathBuf, std::result::Result<CachedPorcelainRecords, String>>,
}

impl PreviewWorktreeEvidence {
    pub(crate) fn new() -> Self {
        Self {
            supports_porcelain_z: None,
            anchor_identities: HashMap::new(),
            worktree_inventories: HashMap::new(),
            porcelain_records: HashMap::new(),
        }
    }

    fn confirm_git_common_dir(
        &self,
        anchor: &Path,
        before: &RepositoryIdentitySnapshot,
    ) -> Result<()> {
        if matches!(before.dot_git, DotGitIdentity::Absent) {
            return Ok(());
        }
        if let Some(Ok(cached)) = self.anchor_identities.get(anchor) {
            if cached.identity == *before {
                return Ok(());
            }
        }
        let git_common_dir = git_path(anchor, "--git-common-dir")?;
        ensure!(
            DirIdentity::capture(&git_common_dir)? == before.common_dir,
            "registered repository is unavailable or changed"
        );
        Ok(())
    }

    fn registered_layout<'a>(
        &mut self,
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
                && ordinary_directory(common)?.is_some(),
            "registered repository is unavailable or changed"
        );
        let anchor_key = &workspace.workspace_anchor;
        if !self.anchor_identities.contains_key(anchor_key) {
            let probed = (|| -> Result<CachedAnchorIdentity> {
                let before = RepositoryIdentitySnapshot::capture_before_git(anchor_key)?;
                ensure!(
                    git_path(anchor_key, "--show-toplevel")? == *anchor_key,
                    "registered repository is unavailable or changed"
                );
                let git_common_dir = git_path(anchor_key, "--git-common-dir")?;
                ensure!(
                    DirIdentity::capture(&git_common_dir)? == before.common_dir,
                    "registered repository is unavailable or changed"
                );
                before.verify_live(anchor_key)?;
                Ok(CachedAnchorIdentity {
                    identity: before,
                    git_common_dir,
                })
            })()
            .map_err(|error| format!("{error:#}"));
            self.anchor_identities.insert(anchor_key.clone(), probed);
        }
        let verify_error = match self.anchor_identities.get(anchor_key) {
            Some(Ok(cached)) => cached.identity.verify_live(anchor_key).err(),
            Some(Err(message)) => bail!("{message}"),
            None => unreachable!("anchor identity inserted above"),
        };
        if let Some(error) = verify_error {
            self.anchor_identities
                .insert(anchor_key.clone(), Err(format!("{error:#}")));
            return Err(error);
        }
        let cached = match self.anchor_identities.get(anchor_key) {
            Some(Ok(cached)) => cached,
            Some(Err(message)) => bail!("{message}"),
            None => unreachable!("anchor identity inserted above"),
        };
        ensure!(
            cached.git_common_dir == common
                && DirIdentity::capture(common)? == cached.identity.common_dir,
            "registered repository is unavailable or changed"
        );
        Ok((worktree, common, admin))
    }

    fn registered_repository<'a>(
        &mut self,
        workspace: &WorkspaceEntry,
        root: &'a ExecutionRootEntry,
    ) -> Result<(&'a WorktreeArtifactMetadata, &'a Path, &'a Path)> {
        let (worktree, common, admin) = self.registered_layout(workspace, root)?;
        if let Some(generation) = &worktree.generation {
            ensure!(
                birth(common)? == generation.repository_birth,
                "registered repository generation has changed"
            );
        }
        Ok((worktree, common, admin))
    }

    fn inventory_contains(
        &mut self,
        workspace: &WorkspaceEntry,
        path: &Path,
        admin: &Path,
    ) -> Result<bool> {
        let anchor_key = &workspace.workspace_anchor;
        if !self.worktree_inventories.contains_key(anchor_key) {
            let probed = self
                .probe_worktree_inventory(workspace)
                .map_err(|error| format!("{error:#}"));
            self.worktree_inventories.insert(anchor_key.clone(), probed);
        }
        let verify_error = match self.worktree_inventories.get(anchor_key) {
            Some(Ok(cached)) => cached.identity.verify_live(anchor_key).err(),
            Some(Err(message)) => bail!("{message}"),
            None => unreachable!("worktree inventory inserted above"),
        };
        if let Some(error) = verify_error {
            self.worktree_inventories
                .insert(anchor_key.clone(), Err(format!("{error:#}")));
            return Err(error);
        }
        let cached = match self.worktree_inventories.get(anchor_key) {
            Some(Ok(cached)) => cached,
            Some(Err(message)) => bail!("{message}"),
            None => unreachable!("worktree inventory inserted above"),
        };
        match &cached.kind {
            CachedWorktreeInventoryKind::NulDelimited(paths) => Ok(paths.contains(path)),
            CachedWorktreeInventoryKind::LegacyLineDelimited(paths) => {
                ensure!(
                    plain_path(path),
                    "legacy Git cannot unambiguously report the registered path"
                );
                let found = paths.contains(path.as_os_str().as_encoded_bytes());
                if found
                    && ordinary_directory(admin)?.is_some()
                    && ordinary_directory(path)?.is_some()
                {
                    verify_legacy_backlink(path, admin)?;
                }
                Ok(found)
            }
        }
    }

    fn probe_worktree_inventory(
        &mut self,
        workspace: &WorkspaceEntry,
    ) -> Result<CachedWorktreeInventory> {
        let anchor = &workspace.workspace_anchor;
        let before = RepositoryIdentitySnapshot::capture_before_git(anchor)?;
        let kind = if self.supports_porcelain_z == Some(false) {
            CachedWorktreeInventoryKind::LegacyLineDelimited(fetch_legacy_worktree_inventory(
                workspace,
            )?)
        } else {
            let output = run_git(anchor, &["worktree", "list", "--porcelain", "-z"])?;
            if is_unknown_porcelain_z_error(&output) {
                self.supports_porcelain_z = Some(false);
                CachedWorktreeInventoryKind::LegacyLineDelimited(fetch_legacy_worktree_inventory(
                    workspace,
                )?)
            } else {
                let paths = parse_nul_worktree_inventory(workspace, output)?;
                self.supports_porcelain_z = Some(true);
                CachedWorktreeInventoryKind::NulDelimited(paths)
            }
        };
        self.confirm_git_common_dir(anchor, &before)?;
        before.verify_live(anchor)?;
        Ok(CachedWorktreeInventory {
            identity: before,
            kind,
        })
    }

    pub(crate) fn checkout_mismatch(
        &mut self,
        workspace: &WorkspaceEntry,
        root: &ExecutionRootEntry,
    ) -> Result<Option<serde_json::Value>> {
        let Some(tree) = root.worktree.as_ref() else {
            return Ok(None);
        };
        let anchor_key = &workspace.workspace_anchor;
        if !self.porcelain_records.contains_key(anchor_key) {
            let probed = (|| -> Result<CachedPorcelainRecords> {
                let before = RepositoryIdentitySnapshot::capture_before_git(anchor_key)?;
                let inventory = git(anchor_key, &["worktree", "list", "--porcelain"])?;
                let records = super::workspace_control::parse_git_worktree_records(
                    std::str::from_utf8(&inventory)?,
                )?;
                self.confirm_git_common_dir(anchor_key, &before)?;
                before.verify_live(anchor_key)?;
                Ok(CachedPorcelainRecords {
                    identity: before,
                    records,
                })
            })()
            .map_err(|error| format!("{error:#}"));
            self.porcelain_records.insert(anchor_key.clone(), probed);
        }
        let records = match self.porcelain_records.get(anchor_key) {
            Some(Ok(cached)) => match cached.identity.verify_live(anchor_key) {
                Ok(()) => cached.records.clone(),
                Err(error) => {
                    self.porcelain_records
                        .insert(anchor_key.clone(), Err(format!("{error:#}")));
                    return Err(error);
                }
            },
            Some(Err(message)) => bail!("{message}"),
            None => unreachable!("porcelain records inserted above"),
        };
        checkout_mismatch_from_records(workspace, root, tree, &records, |workspace, root| {
            self.registered_repository(workspace, root)
        })
    }

    pub(crate) fn require_double_absent(
        &mut self,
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
        let (worktree, _, admin) = self.registered_repository(workspace, root)?;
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
            !self.inventory_contains(workspace, &root.filesystem_path, admin)?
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

    pub(crate) fn require_legacy_absence(
        &mut self,
        workspaces: &[WorkspaceEntry],
        root: &ExecutionRootEntry,
    ) -> Result<()> {
        ensure!(
            path_is_absent(root)?
                && workspaces.iter().any(|workspace| {
                    workspace.workspace_id == root.workspace_id
                        && workspace.workspace_kind.as_deref() != Some("agent_home")
                }),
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
                !self.inventory_contains(
                    workspace,
                    &root.filesystem_path,
                    &root.filesystem_path
                )?,
                "a Git inventory still lists this checkout"
            );
        }
        ensure!(
            path_is_absent(root)?,
            "registered path reappeared during inspection"
        );
        Ok(())
    }
}

#[cfg(test)]
#[allow(dead_code)]
pub(crate) mod test_hooks {
    use std::path::{Path, PathBuf};
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex, OnceLock,
    };

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub(crate) struct RecordedGitCall {
        pub(crate) path: PathBuf,
        pub(crate) args: Vec<String>,
    }

    type ObserverEntry = (usize, PathBuf, Arc<Mutex<Vec<RecordedGitCall>>>);

    fn observers() -> &'static Mutex<Vec<ObserverEntry>> {
        static OBSERVERS: OnceLock<Mutex<Vec<ObserverEntry>>> = OnceLock::new();
        OBSERVERS.get_or_init(|| Mutex::new(Vec::new()))
    }

    pub(crate) struct GitCallRecorder {
        id: usize,
        calls: Arc<Mutex<Vec<RecordedGitCall>>>,
    }

    impl GitCallRecorder {
        pub(crate) fn under(prefix: impl Into<PathBuf>) -> Self {
            static NEXT_ID: AtomicUsize = AtomicUsize::new(1);
            let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
            let calls = Arc::new(Mutex::new(Vec::new()));
            observers().lock().unwrap_or_else(|e| e.into_inner()).push((
                id,
                prefix.into(),
                Arc::clone(&calls),
            ));
            Self { id, calls }
        }

        pub(crate) fn snapshot(&self) -> Vec<RecordedGitCall> {
            self.calls.lock().unwrap_or_else(|e| e.into_inner()).clone()
        }

        pub(crate) fn clear(&self) {
            self.calls.lock().unwrap_or_else(|e| e.into_inner()).clear();
        }
    }

    impl Drop for GitCallRecorder {
        fn drop(&mut self) {
            observers()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .retain(|(id, _, _)| *id != self.id);
        }
    }

    pub(super) fn record(path: &Path, args: &[&str]) {
        let observers = observers().lock().unwrap_or_else(|e| e.into_inner());
        for (_, prefix, calls) in observers.iter() {
            if path.starts_with(prefix) {
                calls
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(RecordedGitCall {
                        path: path.to_path_buf(),
                        args: args.iter().map(|arg| (*arg).to_string()).collect(),
                    });
            }
        }
    }
}

#[cfg(all(test, holon_lib_test_shard = "a"))]
mod tests;
