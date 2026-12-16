use super::*;

#[test]
fn parses_workspace_uri_with_opaque_root() {
    let parsed = parse_workspace_uri(
        "workspace://ws_abc/media/image%20one.png?root=git_worktree_root%3Aws_abc%3A%2Ftmp%2Fwt",
    )
    .unwrap();
    assert_eq!(parsed.workspace_id, "ws_abc");
    assert_eq!(parsed.path, "media/image one.png");
    assert_eq!(
        parsed.execution_root_id.as_deref(),
        Some("git_worktree_root:ws_abc:/tmp/wt")
    );
}

#[test]
fn workspace_uri_query_and_fragment_contract_is_explicit() {
    let parsed =
        parse_workspace_uri("workspace://ws_abc/media/image.png?root=root%3Aone#preview").unwrap();
    assert_eq!(parsed.path, "media/image.png");
    assert_eq!(parsed.execution_root_id.as_deref(), Some("root:one"));
    assert_eq!(
        parse_workspace_uri("workspace://ws_abc/media/image.png?root=one&extra=two"),
        Err(FileLocationError::InvalidWorkspaceUri)
    );
    assert_eq!(
        parse_workspace_uri("workspace://ws_abc/media/image.png?root=one&root=two"),
        Err(FileLocationError::InvalidWorkspaceUri)
    );
}

#[test]
fn chooses_the_most_specific_registered_root() {
    let temp = tempfile::tempdir().unwrap();
    let nested = temp.path().join("nested");
    std::fs::create_dir_all(&nested).unwrap();
    let file = nested.join("file.txt");
    std::fs::write(&file, "nested").unwrap();
    let roots = vec![
        FileRoot {
            workspace_id: "outer".into(),
            execution_root_id: "canonical_root:outer".into(),
            filesystem_path: temp.path().to_path_buf(),
            kind: WorkspaceProjectionKind::CanonicalRoot,
            removed: false,
        },
        FileRoot {
            workspace_id: "nested".into(),
            execution_root_id: "canonical_root:nested".into(),
            filesystem_path: nested,
            kind: WorkspaceProjectionKind::CanonicalRoot,
            removed: false,
        },
    ];
    let location = locate_absolute_path(&roots, &file).unwrap();
    assert_eq!(location.workspace_id, "nested");
    assert_eq!(location.path, "file.txt");
}

#[test]
fn rejects_equally_specific_registered_roots() {
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("file.txt");
    std::fs::write(&file, "ambiguous").unwrap();
    let roots = ["first", "second"]
        .into_iter()
        .map(|id| FileRoot {
            workspace_id: id.into(),
            execution_root_id: id.into(),
            filesystem_path: temp.path().to_path_buf(),
            kind: WorkspaceProjectionKind::CanonicalRoot,
            removed: false,
        })
        .collect::<Vec<_>>();

    assert_eq!(
        locate_absolute_path(&roots, &file),
        Err(FileLocationError::AmbiguousRoot)
    );
}

#[test]
fn rejects_relative_escape() {
    let temp = tempfile::tempdir().unwrap();
    assert_eq!(
        resolve_path_within_root(temp.path(), "../outside"),
        Err(FileLocationError::PathEscapesRoot)
    );
}

#[test]
fn structured_relative_paths_are_not_percent_decoded() {
    let temp = tempfile::tempdir().unwrap();
    let literal = temp.path().join("100%25.txt");
    std::fs::write(&literal, "literal").unwrap();
    let resolved = resolve_path_within_root(temp.path(), "100%25.txt").unwrap();
    assert_eq!(resolved, literal);
}

#[test]
fn removed_nested_root_is_not_hidden_by_parent_root() {
    let temp = tempfile::tempdir().unwrap();
    let nested = temp.path().join("removed");
    std::fs::create_dir_all(&nested).unwrap();
    let file = nested.join("file.txt");
    std::fs::write(&file, "removed").unwrap();
    let roots = vec![
        FileRoot {
            workspace_id: "outer".into(),
            execution_root_id: "canonical_root:outer".into(),
            filesystem_path: temp.path().to_path_buf(),
            kind: WorkspaceProjectionKind::CanonicalRoot,
            removed: false,
        },
        FileRoot {
            workspace_id: "nested".into(),
            execution_root_id: "removed-root".into(),
            filesystem_path: nested,
            kind: WorkspaceProjectionKind::GitWorktreeRoot,
            removed: true,
        },
    ];
    assert_eq!(
        locate_absolute_path(&roots, &file),
        Err(FileLocationError::RootRemoved)
    );
}

#[cfg(unix)]
#[test]
fn rejects_symlink_escape() {
    use std::os::unix::fs::symlink;

    let root = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let outside_file = outside.path().join("secret.txt");
    std::fs::write(&outside_file, "secret").unwrap();
    symlink(&outside_file, root.path().join("escape.txt")).unwrap();

    assert_eq!(
        resolve_path_within_root(root.path(), "escape.txt"),
        Err(FileLocationError::PathEscapesRoot)
    );
}

fn linked_worktree_fixture(root: &Path, name: &str) -> (PathBuf, PathBuf, PathBuf) {
    let repo = root.join("repo");
    let admin = repo.join(".git").join("worktrees").join(name);
    std::fs::create_dir_all(&admin).unwrap();
    let worktree = root.join("worktrees").join(name);
    std::fs::create_dir_all(worktree.join("src")).unwrap();
    let gitfile = worktree.join(".git");
    std::fs::write(&gitfile, format!("gitdir: {}\n", admin.display())).unwrap();
    std::fs::write(admin.join("gitdir"), format!("{}\n", gitfile.display())).unwrap();
    let file = worktree.join("src/lib.rs");
    std::fs::write(&file, "pub fn linked() {}\n").unwrap();
    (repo, worktree, file)
}

#[test]
fn locates_absolute_paths_in_existing_linked_worktree_of_registered_root() {
    let temp = tempfile::tempdir().unwrap();
    let (repo, worktree, file) = linked_worktree_fixture(temp.path(), "wt-one");
    let roots = vec![FileRoot {
        workspace_id: "ws".into(),
        execution_root_id: canonical_execution_root_id("ws"),
        filesystem_path: repo.clone(),
        kind: WorkspaceProjectionKind::CanonicalRoot,
        removed: false,
    }];

    let location = locate_absolute_path_in_linked_worktree(&roots, &file).unwrap();
    assert_eq!(location.workspace_id, "ws");
    assert_eq!(location.path, "src/lib.rs");
    assert_eq!(location.kind, FileLocationKind::File);
    assert_eq!(location.root_kind, WorkspaceProjectionKind::GitWorktreeRoot);
    let root = linked_git_worktree_root("ws", &repo, &worktree).unwrap();
    assert_eq!(location.execution_root_id, root.execution_root_id);
    assert_eq!(root.filesystem_path, worktree);
    assert!(!root.removed);
}

#[test]
fn rejects_unowned_or_forged_git_worktrees() {
    let temp = tempfile::tempdir().unwrap();
    let (repo, worktree, file) = linked_worktree_fixture(temp.path(), "wt-one");
    let roots = vec![FileRoot {
        workspace_id: "ws".into(),
        execution_root_id: canonical_execution_root_id("ws"),
        filesystem_path: repo.clone(),
        kind: WorkspaceProjectionKind::CanonicalRoot,
        removed: false,
    }];

    // A different workspace anchor does not own this worktree.
    assert_eq!(
        linked_git_worktree_root("ws", &temp.path().join("other-repo"), &worktree),
        Err(FileLocationError::RootNotFound)
    );

    // Removed canonical roots do not grant access.
    let mut removed = roots[0].clone();
    removed.removed = true;
    assert_eq!(
        locate_absolute_path_in_linked_worktree(&[removed], &file),
        Err(FileLocationError::RootNotFound)
    );

    // A nested directory is not itself a worktree root.
    assert_eq!(
        linked_git_worktree_root("ws", &repo, &worktree.join("src")),
        Err(FileLocationError::RootNotFound)
    );

    // The admin `gitdir` backlink must point back to this worktree.
    let admin_gitdir = repo.join(".git/worktrees/wt-one/gitdir");
    let original_backlink = std::fs::read_to_string(&admin_gitdir).unwrap();
    std::fs::write(&admin_gitdir, "/somewhere/else/.git\n").unwrap();
    assert_eq!(
        linked_git_worktree_root("ws", &repo, &worktree),
        Err(FileLocationError::RootNotFound)
    );
    std::fs::write(&admin_gitdir, original_backlink).unwrap();

    // Missing admin metadata rejects the worktree instead of trusting `.git`.
    std::fs::remove_file(&admin_gitdir).unwrap();
    assert_eq!(
        linked_git_worktree_root("ws", &repo, &worktree),
        Err(FileLocationError::RootNotFound)
    );
}
