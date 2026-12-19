use super::*;
use crate::mcp::subscriptions::server_host::ServerInstanceKey;

fn host_key(provider: &str, env: &str, kind: &str, id: &str) -> ExclusiveHostKey {
    ExclusiveHostKey::from_verified_parts(provider, env, kind, id).unwrap()
}

fn instance_key(connector_id: &str, tag: u8) -> ServerInstanceKey {
    ServerInstanceKey {
        connector_id: connector_id.to_owned(),
        resolved_version_digest: [tag; 32],
        transport_config_digest: [tag; 32],
        credential_identity_digest: [tag; 32],
        effective_auth_digest: [tag; 32],
        execution_env_digest: [tag; 32],
    }
}

#[test]
fn default_admission_policy_denies_all_exclusive_sources() {
    let policy = ExclusivePushAdmissionPolicy::default();
    assert!(!policy.allows_telegram());
    assert!(!policy.allows_feishu());
    assert_eq!(policy, ExclusivePushAdmissionPolicy::deny_all());
}

#[test]
fn shared_lease_enforces_collect_push_mutual_exclusion_and_monotonic_generations() {
    let coord = ExclusiveCollectorCoordinator::new();
    let bot = host_key("telegram-mcp", "api.telegram.org", "telegram_bot", "123456");
    let k1 = instance_key("tg-ops", 1);
    let k2 = instance_key("tg-alias", 1);

    // 1. Legacy Collect holds generation 1.
    let collect_guard = coord.acquire_legacy_collect(&bot).unwrap();
    assert_eq!(collect_guard.generation(), 1);
    assert!(coord.is_lease_live(&bot, 1, collect_guard.lease_token()));

    // Push cannot acquire while Legacy Collect is active.
    assert!(matches!(
        coord.acquire_standard_push(&bot, &k1),
        Err(ExclusiveLeaseError::Conflict(_))
    ));
    assert!(matches!(
        coord.check_standard_push_compatibility(&bot, &k1),
        Err(ExclusiveLeaseError::Conflict(_))
    ));
    // A second Legacy Collect cannot acquire either.
    assert!(matches!(
        coord.acquire_legacy_collect(&bot),
        Err(ExclusiveLeaseError::Conflict(_))
    ));

    // 2. Confirmed release frees slot; Push acquires generation 2.
    let old_token = collect_guard.lease_token().to_owned();
    collect_guard.release_confirmed();
    assert!(!coord.is_lease_live(&bot, 1, &old_token));

    let push1 = coord.acquire_standard_push(&bot, &k1).unwrap();
    assert_eq!(push1.generation(), 2);
    assert!(push1.fence().is_live());

    // Identical #5582 ServerInstanceKey shares generation 2.
    let push2 = coord.acquire_standard_push(&bot, &k1).unwrap();
    assert_eq!(push2.generation(), 2);
    assert_eq!(push1.lease_token(), push2.lease_token());

    // Different alias / security boundary on same bot is REFUSED.
    assert!(matches!(
        coord.acquire_standard_push(&bot, &k2),
        Err(ExclusiveLeaseError::Conflict(_))
    ));

    // Legacy Collect is REFUSED while Push is active.
    assert!(matches!(
        coord.acquire_legacy_collect(&bot),
        Err(ExclusiveLeaseError::Conflict(_))
    ));

    // First holder release keeps slot active (holders 2 -> 1).
    assert!(!push1.release_confirmed());
    assert!(push2.fence().is_live());
    assert!(matches!(
        coord.acquire_legacy_collect(&bot),
        Err(ExclusiveLeaseError::Conflict(_))
    ));

    // Fencing invalidates late callbacks immediately before final release.
    let late_fence = push2.fence();
    push2.fence_now();
    assert!(!late_fence.is_live());

    // Last holder release frees slot; rollback Collect acquires generation 3.
    assert!(push2.release_confirmed());
    let collect_rollback = coord.acquire_legacy_collect(&bot).unwrap();
    assert_eq!(collect_rollback.generation(), 3);
    collect_rollback.release_confirmed();
}

#[test]
fn unconfirmed_stop_blocks_both_collect_and_push_until_confirmed() {
    let coord = ExclusiveCollectorCoordinator::new();
    let app = host_key("feishu-mcp", "open.feishu.cn", "feishu_app", "cli_a1b2c3");
    let k1 = instance_key("feishu-main", 7);

    // Legacy Collect fails stop confirmation -> blocks Push AND Collect.
    let collect = coord.acquire_legacy_collect(&app).unwrap();
    collect.mark_stop_unconfirmed();
    assert!(coord.is_stop_unconfirmed(&app));
    assert!(matches!(
        coord.acquire_standard_push(&app, &k1),
        Err(ExclusiveLeaseError::StopUnconfirmed)
    ));
    assert!(matches!(
        coord.acquire_legacy_collect(&app),
        Err(ExclusiveLeaseError::StopUnconfirmed)
    ));

    // Once stop is confirmed for generation 1, Push can acquire monotonic generation 2.
    assert!(!coord.confirm_unconfirmed_stop(&app, 999));
    assert!(coord.is_stop_unconfirmed(&app));
    assert!(coord.confirm_unconfirmed_stop(&app, 1));
    assert!(!coord.is_stop_unconfirmed(&app));
    let push = coord.acquire_standard_push(&app, &k1).unwrap();
    assert_eq!(push.generation(), 2);

    // Push fails stop confirmation -> blocks rollback Collect AND Push.
    push.mark_stop_unconfirmed();
    assert!(coord.is_stop_unconfirmed(&app));
    assert!(matches!(
        coord.acquire_legacy_collect(&app),
        Err(ExclusiveLeaseError::StopUnconfirmed)
    ));
    assert!(matches!(
        coord.acquire_standard_push(&app, &k1),
        Err(ExclusiveLeaseError::StopUnconfirmed)
    ));
}

#[test]
fn unsettled_drop_of_collect_and_push_guards_marks_stop_unconfirmed_fail_closed() {
    let coord = ExclusiveCollectorCoordinator::new();
    let bot = host_key("telegram-mcp", "api.telegram.org", "telegram_bot", "777777");
    let k1 = instance_key("tg-drop", 1);

    // Unsettled Drop of ExclusiveCollectLeaseGuard MUST transition to StopUnconfirmed.
    {
        let collect = coord.acquire_legacy_collect(&bot).unwrap();
        assert_eq!(collect.generation(), 1);
        // intentionally dropped without calling release_confirmed()
    }
    assert!(coord.is_stop_unconfirmed(&bot));
    assert!(matches!(
        coord.acquire_legacy_collect(&bot),
        Err(ExclusiveLeaseError::StopUnconfirmed)
    ));
    assert!(matches!(
        coord.acquire_standard_push(&bot, &k1),
        Err(ExclusiveLeaseError::StopUnconfirmed)
    ));
    assert!(coord.confirm_unconfirmed_stop(&bot, 1));

    // Unsettled Drop of ExclusivePushLeaseGuard MUST transition to StopUnconfirmed.
    {
        let push = coord.acquire_standard_push(&bot, &k1).unwrap();
        assert_eq!(push.generation(), 2);
        // intentionally dropped without calling release_confirmed()
    }
    assert!(coord.is_stop_unconfirmed(&bot));
    assert!(matches!(
        coord.acquire_standard_push(&bot, &k1),
        Err(ExclusiveLeaseError::StopUnconfirmed)
    ));
    assert!(matches!(
        coord.acquire_legacy_collect(&bot),
        Err(ExclusiveLeaseError::StopUnconfirmed)
    ));
    // Automatic instance-exit confirmation clears StopUnconfirmed once all holders exited.
    assert_eq!(coord.confirm_unconfirmed_stop_for_instance(&k1), 1);
    assert!(!coord.is_stop_unconfirmed(&bot));
}

#[test]
fn stop_unconfirmed_preserves_multi_holder_count_and_requires_all_holders_to_exit() {
    let coord = ExclusiveCollectorCoordinator::new();
    let bot = host_key("telegram-mcp", "api.telegram.org", "telegram_bot", "888888");
    let k1 = instance_key("tg-multi", 2);

    let h1 = coord.acquire_standard_push(&bot, &k1).unwrap();
    let h2 = coord.acquire_standard_push(&bot, &k1).unwrap();
    let fence2 = h2.fence();
    assert!(fence2.is_live());

    // Holder 1 exits with unconfirmed stop while holder 2 is still alive:
    // - slot reports stop_unconfirmed and blocks new acquisitions
    // - holder 2's commit fence is immediately invalidated
    // - holder count is preserved (active_holders == 1), NOT erased!
    // - confirm_unconfirmed_stop cannot clear while holder 2 still exists!
    h1.mark_stop_unconfirmed();
    assert!(coord.is_stop_unconfirmed(&bot));
    assert!(!fence2.is_live());
    assert!(matches!(
        coord.acquire_standard_push(&bot, &k1),
        Err(ExclusiveLeaseError::StopUnconfirmed)
    ));
    let snap = coord.snapshot();
    assert_eq!(snap.len(), 1);
    assert_eq!(snap[0].state, "stop_unconfirmed");
    assert_eq!(snap[0].active_holders, 1);
    assert!(!coord.confirm_unconfirmed_stop(&bot, 1));
    assert_eq!(coord.confirm_unconfirmed_stop_for_instance(&k1), 0);

    // Once holder 2 exits (even with release_confirmed), slot transitions to
    // StopUnconfirmed (0 holders) because holder 1's exit was unconfirmed!
    assert!(!h2.release_confirmed());
    assert!(coord.is_stop_unconfirmed(&bot));
    let snap2 = coord.snapshot();
    assert_eq!(snap2[0].active_holders, 0);
    // Wrong generation is rejected; exact generation clears cleanly.
    assert!(!coord.confirm_unconfirmed_stop(&bot, 2));
    assert!(coord.confirm_unconfirmed_stop(&bot, 1));
    assert!(!coord.is_stop_unconfirmed(&bot));
}

#[test]
fn commit_fence_linearizes_lock_live_against_fence_active_lease() {
    let coord = ExclusiveCollectorCoordinator::new();
    let bot = host_key("telegram-mcp", "api.telegram.org", "telegram_bot", "999999");
    let k1 = instance_key("tg-fence", 3);

    let guard = coord.acquire_standard_push(&bot, &k1).unwrap();
    let fence = guard.fence();
    let commit_guard = fence.lock_live().expect("live lease acquires commit guard");
    let coord_clone = coord.clone();
    let bot_clone = bot.clone();
    let gen = guard.generation();
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let handle = std::thread::spawn(move || {
        started_tx.send(()).unwrap();
        coord_clone.fence_active_lease(&bot_clone, gen);
        done_tx.send(()).unwrap();
    });
    // Wait deterministically until the worker thread is about to enter fence_active_lease;
    // while commit_guard is held, fence_active_lease cannot complete.
    started_rx.recv().unwrap();
    assert!(matches!(
        done_rx.recv_timeout(std::time::Duration::from_millis(25)),
        Err(std::sync::mpsc::RecvTimeoutError::Timeout)
    ));
    drop(commit_guard);
    done_rx
        .recv_timeout(std::time::Duration::from_secs(2))
        .expect("fence_active_lease completes once commit_guard drops");
    handle.join().unwrap();
    // Once fence_active_lease returned, lock_live must reject immediately.
    assert!(fence.lock_live().is_none());
    assert!(guard.release_confirmed());
}

#[test]
fn mark_stop_unconfirmed_does_not_resurrect_vacant_slot() {
    let coord = ExclusiveCollectorCoordinator::new();
    let bot = host_key("telegram-mcp", "api.telegram.org", "telegram_bot", "666666");
    let k1 = instance_key("tg-vacant", 4);

    // Calling mark_stop_unconfirmed on a Vacant slot (e.g., after the lease
    // already released cleanly) MUST NOT poison the slot into StopUnconfirmed.
    assert!(!coord.mark_stop_unconfirmed(
        &bot,
        1,
        ExclusiveCollectorMode::StandardPush,
        Some(k1.clone()),
    ));
    assert!(!coord.is_stop_unconfirmed(&bot));
    let guard = coord.acquire_standard_push(&bot, &k1).unwrap();
    assert_eq!(guard.generation(), 1);
    assert!(guard.release_confirmed());

    // Even after a real lease has cleanly released back to Vacant, a stale
    // mark_stop_unconfirmed must NOT resurrect StopUnconfirmed.
    assert!(!coord.mark_stop_unconfirmed(&bot, 1, ExclusiveCollectorMode::StandardPush, Some(k1)));
    assert!(!coord.is_stop_unconfirmed(&bot));
    let next = coord.acquire_legacy_collect(&bot).unwrap();
    assert_eq!(next.generation(), 2);
    assert!(coord.mark_stop_unconfirmed(&bot, 2, ExclusiveCollectorMode::LegacyCollect, None));
    assert!(coord.is_stop_unconfirmed(&bot));
    assert!(coord.confirm_unconfirmed_stop(&bot, 2));
    next.release_confirmed();
}

#[test]
fn distinct_bots_or_environments_do_not_conflict() {
    let coord = ExclusiveCollectorCoordinator::new();
    let bot_a = host_key("telegram-mcp", "api.telegram.org", "telegram_bot", "111111");
    let bot_b = host_key("telegram-mcp", "api.telegram.org", "telegram_bot", "222222");
    let bot_a_staging = host_key("telegram-mcp", "127.0.0.1:9999", "telegram_bot", "111111");

    let g1 = coord
        .acquire_standard_push(&bot_a, &instance_key("tg-a", 1))
        .unwrap();
    let g2 = coord
        .acquire_standard_push(&bot_b, &instance_key("tg-b", 2))
        .unwrap();
    let g3 = coord
        .acquire_standard_push(&bot_a_staging, &instance_key("tg-a-staging", 3))
        .unwrap();
    assert_eq!(coord.snapshot().len(), 3);
    assert!(g1.release_confirmed());
    assert!(g2.release_confirmed());
    assert!(g3.release_confirmed());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wait_until_confirmable_and_confirm_waits_for_surviving_push_holders_before_clearing() {
    let coord = ExclusiveCollectorCoordinator::new();
    let bot = host_key("telegram-mcp", "api.telegram.org", "telegram_bot", "555555");
    let k1 = instance_key("tg-r4b1", 9);

    let h1 = coord.acquire_standard_push(&bot, &k1).unwrap();
    let h2 = coord.acquire_standard_push(&bot, &k1).unwrap();
    assert_eq!(h1.generation(), 1);

    // Marking StopUnconfirmed while 2 holders are active increments
    // `unconfirmed_exits` without clearing holders.
    assert!(coord.mark_stop_unconfirmed(&bot, 1, ExclusiveCollectorMode::StandardPush, None));
    assert!(coord.is_stop_unconfirmed(&bot));

    let shutdown = tokio_util::sync::CancellationToken::new();
    let waiter_coord = coord.clone();
    let waiter_bot = bot.clone();
    let waiter_shutdown = shutdown.clone();
    let waiter = tokio::spawn(async move {
        waiter_coord
            .wait_until_confirmable_and_confirm(&waiter_bot, 1, &waiter_shutdown)
            .await
    });

    // While h1 and h2 are still alive, waiter MUST NOT resolve prematurely.
    tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    assert!(!waiter.is_finished());

    // Dropping h1 leaves h2 alive -> waiter STILL waits.
    assert!(!h1.release_confirmed());
    tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    assert!(!waiter.is_finished());

    // Dropping final holder h2 transitions StandardPush -> StopUnconfirmed ->
    // wakes waiter -> atomically confirms and clears to Vacant!
    assert!(!h2.release_confirmed());
    let confirmed = tokio::time::timeout(std::time::Duration::from_secs(2), waiter)
        .await
        .expect("waiter must wake and confirm once final holder exits")
        .unwrap();
    assert!(confirmed);
    assert!(!coord.is_stop_unconfirmed(&bot));

    let next = coord.acquire_legacy_collect(&bot).unwrap();
    assert_eq!(next.generation(), 2);
    next.release_confirmed();
}
