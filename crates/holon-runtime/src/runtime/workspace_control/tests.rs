use super::*;

#[test]
fn parses_porcelain_worktree_records() {
    let records = parse_git_worktree_records(
            "worktree /tmp/repo\nHEAD abc\nbranch refs/heads/main\n\nworktree /tmp/wt\nHEAD def\ndetached\nlocked reason\n",
        )
        .unwrap();
    assert_eq!(records.len(), 2);
    assert_eq!(records[0].branch_ref.as_deref(), Some("refs/heads/main"));
    assert!(records[1].detached);
    assert_eq!(records[1].locked.as_deref(), Some("reason"));
}

#[test]
fn sanitizes_worktree_label() {
    assert_eq!(sanitize_label("feature/issue 1224"), "feature-issue-1224");
    assert_eq!(sanitize_label("///"), "worktree");
}

#[tokio::test]
async fn workspace_git_inventory_loads_once_per_workspace() {
    let mut inventory = WorkspaceGitInventory::default();
    let calls = std::cell::Cell::new(0);
    for path in ["/repo/first", "/repo/second"] {
        let records = inventory
            .records("workspace-one", async {
                calls.set(calls.get() + 1);
                Ok(vec![
                    GitWorktreeRecord {
                        path: PathBuf::from("/repo/first"),
                        head: Some("first".into()),
                        ..Default::default()
                    },
                    GitWorktreeRecord {
                        path: PathBuf::from("/repo/second"),
                        head: Some("second".into()),
                        ..Default::default()
                    },
                ])
            })
            .await
            .as_ref()
            .unwrap();
        assert!(records.contains_key(Path::new(path)));
    }
    assert_eq!(calls.get(), 1);
    let other = inventory
        .records("workspace-two", async {
            calls.set(calls.get() + 1);
            Ok(Vec::new())
        })
        .await
        .as_ref()
        .unwrap();
    assert!(other.is_empty());
    assert_eq!(calls.get(), 2);
}

#[tokio::test]
async fn workspace_git_inventory_reuses_failure_but_next_query_retries() {
    let calls = std::cell::Cell::new(0);
    let mut inventory = WorkspaceGitInventory::default();
    for _ in 0..2 {
        let error = inventory
            .records("workspace", async {
                calls.set(calls.get() + 1);
                Err(anyhow!("inventory unavailable"))
            })
            .await
            .as_ref()
            .unwrap_err();
        assert_eq!(error, "inventory unavailable");
    }
    assert_eq!(calls.get(), 1);

    let mut next_query = WorkspaceGitInventory::default();
    assert!(next_query
        .records("workspace", async {
            calls.set(calls.get() + 1);
            Ok(Vec::new())
        })
        .await
        .is_ok());
    assert_eq!(calls.get(), 2);
}
