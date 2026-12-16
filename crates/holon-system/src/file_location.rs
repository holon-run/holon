use std::path::{Path, PathBuf};

use percent_encoding::percent_decode_str;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::WorkspaceProjectionKind;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileRoot {
    pub workspace_id: String,
    pub execution_root_id: String,
    pub filesystem_path: PathBuf,
    pub kind: WorkspaceProjectionKind,
    pub removed: bool,
}

pub fn decode_percent_encoded_path(value: &str) -> Result<String, FileLocationError> {
    decode_component(value)
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum FileLocationKind {
    File,
    Directory,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct FileLocation {
    pub workspace_id: String,
    pub execution_root_id: String,
    pub path: String,
    pub absolute_path: String,
    pub kind: FileLocationKind,
    pub root_kind: WorkspaceProjectionKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceUriReference {
    pub workspace_id: String,
    pub path: String,
    pub execution_root_id: Option<String>,
}

#[derive(Debug, Clone, Error, PartialEq, Eq)]
pub enum FileLocationError {
    #[error("file reference is not a valid workspace URI")]
    InvalidWorkspaceUri,
    #[error("file path is not valid UTF-8 after percent decoding")]
    InvalidEncoding,
    #[error("path escapes the selected execution root")]
    PathEscapesRoot,
    #[error("path does not exist")]
    PathNotFound,
    #[error("no registered execution root contains the path")]
    RootNotFound,
    #[error("the matching execution root has been removed")]
    RootRemoved,
    #[error("multiple equally specific execution roots contain the path")]
    AmbiguousRoot,
}

pub fn canonical_execution_root_id(workspace_id: &str) -> String {
    format!("canonical_root:{workspace_id}")
}

pub fn parse_workspace_uri(value: &str) -> Result<WorkspaceUriReference, FileLocationError> {
    let rest = value
        .strip_prefix("workspace://")
        .ok_or(FileLocationError::InvalidWorkspaceUri)?;
    let (workspace_id, relative) = rest
        .split_once('/')
        .ok_or(FileLocationError::InvalidWorkspaceUri)?;
    if workspace_id.is_empty() {
        return Err(FileLocationError::InvalidWorkspaceUri);
    }
    let relative = relative.split_once('#').map_or(relative, |(path, _)| path);
    let (path, query) = relative
        .split_once('?')
        .map_or((relative, None), |(path, query)| (path, Some(query)));
    if path.is_empty() {
        return Err(FileLocationError::InvalidWorkspaceUri);
    }
    let execution_root_id = match query {
        None => None,
        Some(query) => {
            let mut root = None;
            for pair in query.split('&') {
                let (key, value) = pair
                    .split_once('=')
                    .ok_or(FileLocationError::InvalidWorkspaceUri)?;
                if key != "root" || value.is_empty() || root.is_some() {
                    return Err(FileLocationError::InvalidWorkspaceUri);
                }
                root = Some(decode_component(value)?);
            }
            root
        }
    };
    Ok(WorkspaceUriReference {
        workspace_id: workspace_id.to_string(),
        path: decode_component(path)?,
        execution_root_id,
    })
}

pub fn resolve_path_within_root(root: &Path, relative: &str) -> Result<PathBuf, FileLocationError> {
    let relative = Path::new(relative);
    if relative.is_absolute() {
        return Err(FileLocationError::PathEscapesRoot);
    }
    let candidate = root.join(relative);
    let normalized = super::workspace::normalize_path(&candidate)
        .map_err(|_| FileLocationError::PathEscapesRoot)?;
    let normalized_root =
        super::workspace::normalize_path(root).map_err(|_| FileLocationError::PathEscapesRoot)?;
    if !normalized.starts_with(&normalized_root) {
        return Err(FileLocationError::PathEscapesRoot);
    }
    if let (Ok(canonical), Ok(canonical_root)) = (
        std::fs::canonicalize(&normalized),
        std::fs::canonicalize(&normalized_root),
    ) {
        if !canonical.starts_with(canonical_root) {
            return Err(FileLocationError::PathEscapesRoot);
        }
    }
    Ok(normalized)
}

pub fn path_is_within_root(path: &Path, root: &Path) -> bool {
    let Ok(normalized) = super::workspace::normalize_path(path) else {
        return false;
    };
    let Ok(normalized_root) = super::workspace::normalize_path(root) else {
        return false;
    };
    if !normalized.starts_with(&normalized_root) {
        return false;
    }
    if let (Ok(canonical), Ok(canonical_root)) = (
        std::fs::canonicalize(&normalized),
        std::fs::canonicalize(&normalized_root),
    ) {
        return canonical.starts_with(canonical_root);
    }
    true
}

pub fn location_for_relative_path(
    root: &FileRoot,
    relative: &str,
) -> Result<FileLocation, FileLocationError> {
    if root.removed {
        return Err(FileLocationError::RootRemoved);
    }
    let absolute = resolve_path_within_root(&root.filesystem_path, relative)?;
    let metadata = std::fs::metadata(&absolute).map_err(|_| FileLocationError::PathNotFound)?;
    let relative = absolute
        .strip_prefix(
            super::workspace::normalize_path(&root.filesystem_path)
                .map_err(|_| FileLocationError::PathEscapesRoot)?,
        )
        .map_err(|_| FileLocationError::PathEscapesRoot)?;
    Ok(FileLocation {
        workspace_id: root.workspace_id.clone(),
        execution_root_id: root.execution_root_id.clone(),
        path: path_to_slash_string(relative),
        absolute_path: absolute.to_string_lossy().into_owned(),
        kind: if metadata.is_dir() {
            FileLocationKind::Directory
        } else {
            FileLocationKind::File
        },
        root_kind: root.kind,
    })
}

pub fn locate_absolute_path(
    roots: &[FileRoot],
    absolute_path: &Path,
) -> Result<FileLocation, FileLocationError> {
    if !absolute_path.is_absolute() {
        return Err(FileLocationError::RootNotFound);
    }
    let normalized = super::workspace::normalize_path(absolute_path)
        .map_err(|_| FileLocationError::RootNotFound)?;
    let mut matches = roots
        .iter()
        .filter_map(|root| {
            let normalized_root = super::workspace::normalize_path(&root.filesystem_path).ok()?;
            normalized
                .starts_with(&normalized_root)
                .then_some((root, normalized_root.components().count()))
        })
        .collect::<Vec<_>>();
    let Some(max_depth) = matches.iter().map(|(_, depth)| *depth).max() else {
        return Err(FileLocationError::RootNotFound);
    };
    matches.retain(|(_, depth)| *depth == max_depth);
    if matches.len() != 1 {
        return Err(FileLocationError::AmbiguousRoot);
    }
    let root = matches[0].0;
    if root.removed {
        return Err(FileLocationError::RootRemoved);
    }
    let relative = normalized
        .strip_prefix(
            super::workspace::normalize_path(&root.filesystem_path)
                .map_err(|_| FileLocationError::RootNotFound)?,
        )
        .map_err(|_| FileLocationError::RootNotFound)?;
    location_for_relative_path(root, &path_to_slash_string(relative))
}

fn existing_git_worktree_admin_links_back(worktree_root: &Path, admin_gitdir: &Path) -> bool {
    if !admin_gitdir.is_dir() {
        return false;
    }
    let Ok(backlink) = std::fs::read_to_string(admin_gitdir.join("gitdir")) else {
        return false;
    };
    let backlink = Path::new(backlink.trim());
    let backlink = if backlink.is_absolute() {
        backlink.to_path_buf()
    } else {
        admin_gitdir.join(backlink)
    };
    let Ok(normalized_backlink) = super::workspace::normalize_path(&backlink) else {
        return false;
    };
    let Ok(expected) = super::workspace::normalize_path(&worktree_root.join(".git")) else {
        return false;
    };
    normalized_backlink == expected
}

/// Build a read-only execution root for an existing linked Git worktree that
/// belongs to `workspace_anchor`. The worktree's `.git` file must point into
/// that checkout's `.git/worktrees` admin directory, and the admin `gitdir`
/// file must point back to the worktree, so a path cannot claim workspace
/// ownership by naming alone.
pub fn linked_git_worktree_root(
    workspace_id: &str,
    workspace_anchor: &Path,
    worktree_path: &Path,
) -> Result<FileRoot, FileLocationError> {
    if workspace_id.is_empty() || !worktree_path.is_absolute() {
        return Err(FileLocationError::RootNotFound);
    }
    let normalized_worktree = super::workspace::normalize_path(worktree_path)
        .map_err(|_| FileLocationError::RootNotFound)?;
    let worktree = super::workspace::detect_existing_git_worktree(&normalized_worktree)
        .map_err(|_| FileLocationError::RootNotFound)?
        .ok_or(FileLocationError::RootNotFound)?;
    if worktree.worktree_root != normalized_worktree
        || !existing_git_worktree_admin_links_back(&normalized_worktree, &worktree.gitdir)
    {
        return Err(FileLocationError::RootNotFound);
    }
    let parent_anchor = super::workspace::normalize_path(&worktree.parent_workspace_anchor)
        .map_err(|_| FileLocationError::RootNotFound)?;
    let expected_anchor = super::workspace::normalize_path(workspace_anchor)
        .map_err(|_| FileLocationError::RootNotFound)?;
    if parent_anchor != expected_anchor || !normalized_worktree.exists() {
        return Err(FileLocationError::RootNotFound);
    }
    Ok(FileRoot {
        workspace_id: workspace_id.to_string(),
        execution_root_id: format!(
            "git_worktree_root:{workspace_id}:{}",
            normalized_worktree.display()
        ),
        filesystem_path: normalized_worktree,
        kind: WorkspaceProjectionKind::GitWorktreeRoot,
        removed: false,
    })
}

/// Locate an absolute path inside an existing linked Git worktree of a
/// registered canonical workspace root. Callers use this only as a fallback
/// when no registered root claims the path.
pub fn locate_absolute_path_in_linked_worktree(
    roots: &[FileRoot],
    absolute_path: &Path,
) -> Result<FileLocation, FileLocationError> {
    if !absolute_path.is_absolute() {
        return Err(FileLocationError::RootNotFound);
    }
    let normalized = super::workspace::normalize_path(absolute_path)
        .map_err(|_| FileLocationError::RootNotFound)?;
    let worktree = super::workspace::detect_existing_git_worktree(&normalized)
        .map_err(|_| FileLocationError::RootNotFound)?
        .ok_or(FileLocationError::RootNotFound)?;
    let parent_anchor = super::workspace::normalize_path(&worktree.parent_workspace_anchor)
        .map_err(|_| FileLocationError::RootNotFound)?;
    let owner = roots
        .iter()
        .find(|root| {
            root.kind == WorkspaceProjectionKind::CanonicalRoot
                && !root.removed
                && super::workspace::normalize_path(&root.filesystem_path)
                    .ok()
                    .as_deref()
                    == Some(parent_anchor.as_path())
        })
        .ok_or(FileLocationError::RootNotFound)?;
    let root = linked_git_worktree_root(
        &owner.workspace_id,
        &owner.filesystem_path,
        &worktree.worktree_root,
    )?;
    let relative = normalized
        .strip_prefix(&root.filesystem_path)
        .map_err(|_| FileLocationError::RootNotFound)?;
    location_for_relative_path(&root, &path_to_slash_string(relative))
}

fn decode_component(value: &str) -> Result<String, FileLocationError> {
    percent_decode_str(value)
        .decode_utf8()
        .map(|value| value.into_owned())
        .map_err(|_| FileLocationError::InvalidEncoding)
}

fn path_to_slash_string(path: &Path) -> String {
    path.components()
        .map(|component| component.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

#[cfg(test)]
mod tests;
