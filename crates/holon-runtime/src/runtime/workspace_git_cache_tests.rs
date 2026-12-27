use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::sync::Notify;

fn status_key(root_id: &str, generation: &str) -> WorktreeStatusKey {
    WorktreeStatusKey {
        workspace_id: "ws_1".into(),
        execution_root_id: root_id.into(),
        filesystem_path: PathBuf::from(format!("/tmp/{root_id}")),
        generation_token: generation.into(),
        head_commit: Some("abc123".into()),
        branch_ref: Some("refs/heads/feat".into()),
        detached: false,
        locked: None,
    }
}

#[tokio::test]
async fn singleflight_deduplicates_concurrent_loads_and_preserves_inspected_at() {
    let cache = WorkspaceStateGitCache::with_limits(Duration::from_secs(30), 8, 8, 8, 4);
    let key = status_key("root_a", "0123456789abcdef0123456789abcdef");
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let calls = Arc::new(AtomicUsize::new(0));
    let original_ts = DateTime::parse_from_rfc3339("2026-06-01T12:00:00Z")
        .unwrap()
        .with_timezone(&Utc);

    let c1 = {
        let cache = &cache;
        let key = key.clone();
        let started = started.clone();
        let release = release.clone();
        let calls = calls.clone();
        async move {
            cache
                .get_or_load_worktree_status(key, false, || {
                    let started = started.clone();
                    let release = release.clone();
                    let calls = calls.clone();
                    async move {
                        calls.fetch_add(1, Ordering::SeqCst);
                        started.notify_one();
                        release.notified().await;
                        Ok(CachedWorktreeStatus {
                            changed_files: vec!["a.rs".into()],
                            inspected_at: original_ts,
                        })
                    }
                })
                .await
        }
    };
    let c2 = {
        let cache = &cache;
        let key = key.clone();
        let started = started.clone();
        let calls = calls.clone();
        async move {
            started.notified().await;
            cache
                .get_or_load_worktree_status(key, false, || {
                    let calls = calls.clone();
                    async move {
                        calls.fetch_add(1, Ordering::SeqCst);
                        unreachable!("follower must join singleflight leader");
                    }
                })
                .await
        }
    };
    let releaser = {
        let cache = &cache;
        let key = key.clone();
        let release = release.clone();
        async move {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                let joined = cache
                    .statuses
                    .state
                    .lock()
                    .unwrap()
                    .entries
                    .get(&key)
                    .and_then(|slot| slot.in_flight.as_ref())
                    .is_some_and(|flight| flight.joined_followers.load(Ordering::SeqCst) >= 1);
                if joined {
                    release.notify_one();
                    break;
                }
                assert!(
                    Instant::now() < deadline,
                    "timed out waiting for follower to join singleflight"
                );
                tokio::task::yield_now().await;
            }
        }
    };

    let (r1, r2, _) = tokio::join!(c1, c2, releaser);
    let (s1, from_cache_1) = r1.unwrap();
    let (s2, from_cache_2) = r2.unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(!from_cache_1);
    assert!(from_cache_2);
    assert_eq!(s1.inspected_at, original_ts);
    assert_eq!(s2.inspected_at, original_ts);

    // Subsequent warm hit preserves original `inspected_at` timestamp.
    let (s3, from_cache_3) = cache
        .get_or_load_worktree_status(key, false, || async {
            unreachable!("warm cache hit must not reload");
        })
        .await
        .unwrap();
    assert!(from_cache_3);
    assert_eq!(s3.inspected_at, original_ts);
    assert_eq!(s3.changed_files, vec!["a.rs".to_string()]);
}

#[tokio::test]
async fn refresh_and_invalidation_do_not_join_old_flight_and_late_old_flight_cannot_overwrite() {
    let cache = Arc::new(WorkspaceStateGitCache::with_limits(
        Duration::from_secs(30),
        8,
        8,
        8,
        4,
    ));
    let key = status_key("root_race", "fedcba9876543210fedcba9876543210");
    let old_started = Arc::new(Notify::new());
    let release_old = Arc::new(Notify::new());

    let ts_old = DateTime::parse_from_rfc3339("2026-06-01T12:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    let ts_new = DateTime::parse_from_rfc3339("2026-06-01T12:05:00Z")
        .unwrap()
        .with_timezone(&Utc);

    let cache_old = cache.clone();
    let key_old = key.clone();
    let old_started_clone = old_started.clone();
    let release_old_clone = release_old.clone();
    let old_task = tokio::spawn(async move {
        cache_old
            .get_or_load_worktree_status(key_old, false, || {
                let old_started = old_started_clone.clone();
                let release_old = release_old_clone.clone();
                async move {
                    old_started.notify_one();
                    release_old.notified().await;
                    Ok(CachedWorktreeStatus {
                        changed_files: vec!["stale.txt".into()],
                        inspected_at: ts_old,
                    })
                }
            })
            .await
    });

    old_started.notified().await;

    // 1. Refresh caller bypasses the old in-flight query and writes the newer epoch value.
    let (fresh, from_cache) = cache
        .get_or_load_worktree_status(key.clone(), true, || async {
            Ok(CachedWorktreeStatus {
                changed_files: Vec::new(),
                inspected_at: ts_new,
            })
        })
        .await
        .unwrap();
    assert!(!from_cache);
    assert!(fresh.changed_files.is_empty());
    assert_eq!(fresh.inspected_at, ts_new);

    // 2. Now let the old pre-refresh flight finish late: it MUST NOT overwrite the newer value!
    release_old.notify_one();
    let (old_res, _) = old_task.await.unwrap().unwrap();
    assert_eq!(old_res.changed_files, vec!["stale.txt".to_string()]);

    let (current, hit) = cache
        .get_or_load_worktree_status(key.clone(), false, || async {
            unreachable!("post-refresh entry must remain intact in cache");
        })
        .await
        .unwrap();
    assert!(hit);
    assert!(current.changed_files.is_empty());
    assert_eq!(current.inspected_at, ts_new);

    // 3. Mutation invalidation while a flight is active also prevents joining or late writeback.
    let pre_mut_started = Arc::new(Notify::new());
    let release_pre_mut = Arc::new(Notify::new());
    let cache_mut = cache.clone();
    let key_mut = key.clone();
    let pre_mut_started_c = pre_mut_started.clone();
    let release_pre_mut_c = release_pre_mut.clone();
    let pre_mut_task = tokio::spawn(async move {
        cache_mut
            .get_or_load_worktree_status(key_mut, true, || {
                let started = pre_mut_started_c.clone();
                let release = release_pre_mut_c.clone();
                async move {
                    started.notify_one();
                    release.notified().await;
                    Ok(CachedWorktreeStatus {
                        changed_files: vec!["pre_mutation.txt".into()],
                        inspected_at: ts_old,
                    })
                }
            })
            .await
    });
    pre_mut_started.notified().await;
    cache.invalidate_workspace("ws_1");

    // Post-invalidation non-refresh caller must NOT join `pre_mut_task`.
    let post_calls = AtomicUsize::new(0);
    let (post_val, post_hit) = cache
        .get_or_load_worktree_status(key.clone(), false, || {
            post_calls.fetch_add(1, Ordering::SeqCst);
            async {
                Ok(CachedWorktreeStatus {
                    changed_files: vec!["post_mutation.txt".into()],
                    inspected_at: ts_new,
                })
            }
        })
        .await
        .unwrap();
    assert_eq!(post_calls.load(Ordering::SeqCst), 1);
    assert!(!post_hit);
    assert_eq!(
        post_val.changed_files,
        vec!["post_mutation.txt".to_string()]
    );

    release_pre_mut.notify_one();
    let _ = pre_mut_task.await.unwrap();

    let (still_post, still_hit) = cache
        .get_or_load_worktree_status(key, false, || async {
            unreachable!("late pre-mutation flight must not clobber post-mutation value");
        })
        .await
        .unwrap();
    assert!(still_hit);
    assert_eq!(
        still_post.changed_files,
        vec!["post_mutation.txt".to_string()]
    );
}

#[tokio::test]
async fn failed_refresh_never_falls_back_to_stale_success_and_cancelled_leader_is_retryable() {
    let cache = Arc::new(WorkspaceStateGitCache::with_limits(
        Duration::from_secs(30),
        8,
        8,
        8,
        4,
    ));
    let key = status_key("root_err", "11112222333344445555666677778888");
    let ts = Utc::now();

    // Populate initial cached success.
    cache
        .get_or_load_worktree_status(key.clone(), false, || async move {
            Ok(CachedWorktreeStatus {
                changed_files: Vec::new(),
                inspected_at: ts,
            })
        })
        .await
        .unwrap();

    // Refresh fails: must return Err AND clear old success so next non-refresh call reloads.
    let err = cache
        .get_or_load_worktree_status(key.clone(), true, || async {
            Err("git status failed".into())
        })
        .await
        .unwrap_err();
    assert_eq!(err, "git status failed");

    let reloaded = AtomicUsize::new(0);
    let (after_err, hit) = cache
        .get_or_load_worktree_status(key.clone(), false, || {
            reloaded.fetch_add(1, Ordering::SeqCst);
            async move {
                Ok(CachedWorktreeStatus {
                    changed_files: vec!["recovered.rs".into()],
                    inspected_at: ts,
                })
            }
        })
        .await
        .unwrap();
    assert_eq!(reloaded.load(Ordering::SeqCst), 1);
    assert!(!hit);
    assert_eq!(after_err.changed_files, vec!["recovered.rs".to_string()]);

    // Cancelled leader cleans up in-flight slot so followers and later callers retry cleanly.
    let cancel_key = status_key("root_cancel", "aaaabbbbccccddddeeeeffff00001111");
    let leader_entered = Arc::new(Notify::new());
    let cache_leader = cache.clone();
    let cancel_key_leader = cancel_key.clone();
    let leader_entered_c = leader_entered.clone();
    let leader = tokio::spawn(async move {
        cache_leader
            .get_or_load_worktree_status(cancel_key_leader, false, || {
                let entered = leader_entered_c.clone();
                async move {
                    entered.notify_one();
                    std::future::pending::<std::result::Result<CachedWorktreeStatus, String>>()
                        .await
                }
            })
            .await
    });
    leader_entered.notified().await;

    let cache_follower = cache.clone();
    let cancel_key_follower = cancel_key.clone();
    let follower_loads = Arc::new(AtomicUsize::new(0));
    let follower_loads_c = follower_loads.clone();
    let follower = tokio::spawn(async move {
        cache_follower
            .get_or_load_worktree_status(cancel_key_follower, false, || {
                let loads = follower_loads_c.clone();
                async move {
                    loads.fetch_add(1, Ordering::SeqCst);
                    Ok(CachedWorktreeStatus {
                        changed_files: vec!["from_retry.rs".into()],
                        inspected_at: ts,
                    })
                }
            })
            .await
    });

    tokio::time::sleep(Duration::from_millis(10)).await;
    leader.abort();
    let _ = leader.await;

    let (retried, _) = follower.await.unwrap().unwrap();
    assert_eq!(follower_loads.load(Ordering::SeqCst), 1);
    assert_eq!(retried.changed_files, vec!["from_retry.rs".to_string()]);
}

#[tokio::test]
async fn empty_generation_never_reuses_cached_status_and_capacity_is_bounded() {
    let cache = WorkspaceStateGitCache::with_limits(Duration::from_secs(30), 2, 2, 3, 4);
    let legacy_key = status_key("legacy_root", "");
    let calls = AtomicUsize::new(0);
    for _ in 0..3 {
        let (_, from_cache) = cache
            .get_or_load_worktree_status(legacy_key.clone(), false, || {
                let n = calls.fetch_add(1, Ordering::SeqCst) + 1;
                async move {
                    Ok(CachedWorktreeStatus {
                        changed_files: vec![format!("file_{n}.txt")],
                        inspected_at: Utc::now(),
                    })
                }
            })
            .await
            .unwrap();
        assert!(
            !from_cache,
            "generationless root must never hit cross-request cache"
        );
    }
    assert_eq!(calls.load(Ordering::SeqCst), 3);

    // Bounded capacity (max_statuses = 3).
    for idx in 0..10 {
        let key = status_key(&format!("root_{idx}"), &format!("{idx:032x}"));
        cache
            .get_or_load_worktree_status(key, false, || async {
                Ok(CachedWorktreeStatus {
                    changed_files: Vec::new(),
                    inspected_at: Utc::now(),
                })
            })
            .await
            .unwrap();
        assert!(
            cache.statuses.entry_count() <= 3,
            "status cache exceeded max capacity: {}",
            cache.statuses.entry_count()
        );
    }
}

#[tokio::test]
async fn invalidated_evicted_flight_finishing_out_of_order_never_resurrects_or_clears_reloaded_slot(
) {
    let cache = Arc::new(WorkspaceStateGitCache::with_limits(
        Duration::from_secs(30),
        1,
        1,
        1,
        4,
    ));
    let key_a = status_key("root_a", "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");
    let key_b = status_key("root_b", "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb");
    let ts_old = DateTime::parse_from_rfc3339("2026-06-01T12:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    let ts_new = DateTime::parse_from_rfc3339("2026-06-01T12:05:00Z")
        .unwrap()
        .with_timezone(&Utc);

    // Case 1: Stale `Ok` completion after per-key invalidation -> capacity-1 eviction -> reload
    // (where recreated slot for `key_a` resets back to epoch 0) must NOT overwrite `new_a`,
    // while still notifying original pre-invalidation waiters.
    let old_ok_started = Arc::new(Notify::new());
    let release_old_ok = Arc::new(Notify::new());
    let leader_ok = {
        let cache = cache.clone();
        let key_a = key_a.clone();
        let started = old_ok_started.clone();
        let release = release_old_ok.clone();
        tokio::spawn(async move {
            cache
                .get_or_load_worktree_status(key_a, false, || {
                    let started = started.clone();
                    let release = release.clone();
                    async move {
                        started.notify_one();
                        release.notified().await;
                        Ok(CachedWorktreeStatus {
                            changed_files: vec!["stale_a.rs".into()],
                            inspected_at: ts_old,
                        })
                    }
                })
                .await
        })
    };
    old_ok_started.notified().await;

    let follower_ok = {
        let cache = cache.clone();
        let key_a = key_a.clone();
        tokio::spawn(async move {
            cache
                .get_or_load_worktree_status(key_a, false, || async {
                    unreachable!("pre-invalidation follower must join active flight");
                })
                .await
        })
    };
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let joined = cache
            .statuses
            .state
            .lock()
            .unwrap()
            .entries
            .get(&key_a)
            .and_then(|slot| slot.in_flight.as_ref())
            .is_some_and(|flight| flight.joined_followers.load(Ordering::SeqCst) >= 1);
        if joined {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for pre-invalidation follower to join"
        );
        tokio::task::yield_now().await;
    }

    // Invalidate `key_a` by key (leaves `global_epoch == 0`, bumps `key_a` slot to epoch 1),
    // then load `key_b` in capacity-1 cache to evict `key_a`'s idle invalidated slot.
    cache.invalidate_execution_root("root_a");
    cache
        .get_or_load_worktree_status(key_b.clone(), false, || async move {
            Ok(CachedWorktreeStatus {
                changed_files: vec!["b.rs".into()],
                inspected_at: ts_new,
            })
        })
        .await
        .unwrap();
    assert!(!cache
        .statuses
        .state
        .lock()
        .unwrap()
        .entries
        .contains_key(&key_a));

    // Reload `key_a`: its recreated slot starts back at `epoch == 0` and caches `new_a.rs`.
    let (reloaded, reloaded_hit) = cache
        .get_or_load_worktree_status(key_a.clone(), false, || async move {
            Ok(CachedWorktreeStatus {
                changed_files: vec!["new_a.rs".into()],
                inspected_at: ts_new,
            })
        })
        .await
        .unwrap();
    assert!(!reloaded_hit);
    assert_eq!(reloaded.changed_files, vec!["new_a.rs".to_string()]);

    // Release the first `key_a` load (`epoch == 0`): original leader and joined follower
    // still receive its result, but cache writeback is skipped because `flight_id` no longer owns the slot.
    release_old_ok.notify_one();
    let (leader_val, leader_hit) = leader_ok.await.unwrap().unwrap();
    let (follower_val, follower_hit) = follower_ok.await.unwrap().unwrap();
    assert!(!leader_hit);
    assert!(follower_hit);
    assert_eq!(leader_val.changed_files, vec!["stale_a.rs".to_string()]);
    assert_eq!(follower_val.changed_files, vec!["stale_a.rs".to_string()]);

    let (cached_after_old_ok, hit_after_old_ok) = cache
        .get_or_load_worktree_status(key_a.clone(), false, || async {
            unreachable!("reloaded entry must remain cached and uncorrupted");
        })
        .await
        .unwrap();
    assert!(hit_after_old_ok);
    assert_eq!(
        cached_after_old_ok.changed_files,
        vec!["new_a.rs".to_string()]
    );
    assert_eq!(cached_after_old_ok.inspected_at, ts_new);

    // Case 2: Stale `Err` completion after invalidation -> eviction -> reload must NOT clear `new_a`.
    cache.invalidate_execution_root("root_a");
    let old_err_started = Arc::new(Notify::new());
    let release_old_err = Arc::new(Notify::new());
    let leader_err = {
        let cache = cache.clone();
        let key_a = key_a.clone();
        let started = old_err_started.clone();
        let release = release_old_err.clone();
        tokio::spawn(async move {
            cache
                .get_or_load_worktree_status(key_a, false, || {
                    let started = started.clone();
                    let release = release.clone();
                    async move {
                        started.notify_one();
                        release.notified().await;
                        Err("stale load failed".into())
                    }
                })
                .await
        })
    };
    old_err_started.notified().await;
    cache.invalidate_execution_root("root_a");
    cache
        .get_or_load_worktree_status(key_b.clone(), false, || async move {
            Ok(CachedWorktreeStatus {
                changed_files: vec!["b2.rs".into()],
                inspected_at: ts_new,
            })
        })
        .await
        .unwrap();
    cache
        .get_or_load_worktree_status(key_a.clone(), false, || async move {
            Ok(CachedWorktreeStatus {
                changed_files: vec!["new_a_after_err.rs".into()],
                inspected_at: ts_new,
            })
        })
        .await
        .unwrap();

    release_old_err.notify_one();
    let old_err = leader_err.await.unwrap().unwrap_err();
    assert_eq!(old_err, "stale load failed");

    let (cached_after_old_err, hit_after_old_err) = cache
        .get_or_load_worktree_status(key_a.clone(), false, || async {
            unreachable!("stale error must not clear reloaded entry");
        })
        .await
        .unwrap();
    assert!(hit_after_old_err);
    assert_eq!(
        cached_after_old_err.changed_files,
        vec!["new_a_after_err.rs".to_string()]
    );

    // Case 3: Missing slot on completion (when `key_b` still occupies capacity-1 cache)
    // must NOT recreate `key_a` or evict `key_b`.
    cache.invalidate_execution_root("root_a");
    let evicted_started = Arc::new(Notify::new());
    let release_evicted = Arc::new(Notify::new());
    let leader_evicted = {
        let cache = cache.clone();
        let key_a = key_a.clone();
        let started = evicted_started.clone();
        let release = release_evicted.clone();
        tokio::spawn(async move {
            cache
                .get_or_load_worktree_status(key_a, false, || {
                    let started = started.clone();
                    let release = release.clone();
                    async move {
                        started.notify_one();
                        release.notified().await;
                        Ok(CachedWorktreeStatus {
                            changed_files: vec!["zombie_a.rs".into()],
                            inspected_at: ts_old,
                        })
                    }
                })
                .await
        })
    };
    evicted_started.notified().await;
    cache.invalidate_execution_root("root_a");
    cache
        .get_or_load_worktree_status(key_b.clone(), false, || async move {
            Ok(CachedWorktreeStatus {
                changed_files: vec!["b_kept.rs".into()],
                inspected_at: ts_new,
            })
        })
        .await
        .unwrap();

    release_evicted.notify_one();
    let _ = leader_evicted.await.unwrap().unwrap();

    let (b_cached, b_hit) = cache
        .get_or_load_worktree_status(key_b, false, || async {
            unreachable!("evicted flight completion must not evict current occupant key_b");
        })
        .await
        .unwrap();
    assert!(b_hit);
    assert_eq!(b_cached.changed_files, vec!["b_kept.rs".to_string()]);
}
