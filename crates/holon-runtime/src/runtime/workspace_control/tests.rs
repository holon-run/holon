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
    let cache = WorkspaceStateGitCache::new();
    let calls = std::sync::atomic::AtomicUsize::new(0);
    let key_one = WorkspaceInventoryKey {
        workspace_id: "workspace-one".into(),
        workspace_anchor: PathBuf::from("/repo"),
    };
    for path in ["/repo/first", "/repo/second"] {
        let (records, _) = cache
            .get_or_load_inventory(key_one.clone(), false, || {
                calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                async {
                    let mut map = HashMap::new();
                    map.insert(
                        PathBuf::from("/repo/first"),
                        GitWorktreeRecord {
                            path: PathBuf::from("/repo/first"),
                            head: Some("first".into()),
                            ..Default::default()
                        },
                    );
                    map.insert(
                        PathBuf::from("/repo/second"),
                        GitWorktreeRecord {
                            path: PathBuf::from("/repo/second"),
                            head: Some("second".into()),
                            ..Default::default()
                        },
                    );
                    Ok(Arc::new(map))
                }
            })
            .await
            .unwrap();
        assert!(records.contains_key(Path::new(path)));
    }
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    let key_two = WorkspaceInventoryKey {
        workspace_id: "workspace-two".into(),
        workspace_anchor: PathBuf::from("/repo-two"),
    };
    let (other, _) = cache
        .get_or_load_inventory(key_two, false, || {
            calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            async { Ok(Arc::new(HashMap::new())) }
        })
        .await
        .unwrap();
    assert!(other.is_empty());
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
}

#[tokio::test]
async fn workspace_git_inventory_reuses_failure_but_next_query_retries() {
    let calls = std::sync::atomic::AtomicUsize::new(0);
    let cache = WorkspaceStateGitCache::new();
    let key = WorkspaceInventoryKey {
        workspace_id: "workspace".into(),
        workspace_anchor: PathBuf::from("/repo"),
    };
    let error = cache
        .get_or_load_inventory(key.clone(), false, || {
            calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            async { Err("inventory unavailable".into()) }
        })
        .await
        .unwrap_err();
    assert_eq!(error, "inventory unavailable");
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);

    // Failures are never cached across queries: the next query retries cleanly.
    assert!(cache
        .get_or_load_inventory(key, false, || {
            calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            async { Ok(Arc::new(HashMap::new())) }
        })
        .await
        .is_ok());
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
}
