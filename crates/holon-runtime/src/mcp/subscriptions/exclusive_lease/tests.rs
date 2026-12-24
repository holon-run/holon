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
fn default_admission_policy_admits_known_exclusive_standard_push_sources() {
    let policy = ExclusivePushAdmissionPolicy::default();
    assert!(policy.allows_telegram());
    assert!(policy.allows_feishu());
    assert_eq!(policy, ExclusivePushAdmissionPolicy::allow_all());

    let denied = ExclusivePushAdmissionPolicy::deny_all();
    assert!(!denied.allows_telegram());
    assert!(!denied.allows_feishu());
}

#[test]
fn shared_lease_enforces_boundary_exclusivity_fencing_and_monotonic_generations() {
    let coord = ExclusiveCollectorCoordinator::new();
    let bot = host_key("telegram-mcp", "api.telegram.org", "telegram_bot", "123456");
    let k1 = instance_key("tg-ops", 1);
    let k2 = instance_key("tg-alias", 1);

    // 1. Standard Push holds generation 1.
    let push1 = coord.acquire_standard_push(&bot, &k1).unwrap();
    assert_eq!(push1.generation(), 1);
    assert!(push1.fence().is_live());
    assert!(coord.is_lease_live(&bot, 1, push1.lease_token()));

    // Identical #5582 ServerInstanceKey shares generation 1.
    assert!(coord.check_standard_push_compatibility(&bot, &k1).is_ok());
    let push2 = coord.acquire_standard_push(&bot, &k1).unwrap();
    assert_eq!(push2.generation(), 1);
    assert_eq!(push1.lease_token(), push2.lease_token());

    // Different alias / security boundary on same bot is REFUSED.
    assert!(matches!(
        coord.check_standard_push_compatibility(&bot, &k2),
        Err(ExclusiveLeaseError::Conflict(_))
    ));
    assert!(matches!(
        coord.acquire_standard_push(&bot, &k2),
        Err(ExclusiveLeaseError::Conflict(_))
    ));

    // First holder release keeps slot active (holders 2 -> 1).
    assert!(!push1.release_confirmed());
    assert!(push2.fence().is_live());
    assert!(matches!(
        coord.acquire_standard_push(&bot, &k2),
        Err(ExclusiveLeaseError::Conflict(_))
    ));

    // Fencing invalidates late callbacks immediately before final release.
    let late_fence = push2.fence();
    push2.fence_now();
    assert!(!late_fence.is_live());

    // Last holder release frees slot; next collector acquires monotonic generation 2.
    assert!(push2.release_confirmed());
    let next = coord.acquire_standard_push(&bot, &k2).unwrap();
    assert_eq!(next.generation(), 2);
    assert!(next.release_confirmed());
}

#[test]
fn unconfirmed_stop_blocks_new_collectors_until_confirmed() {
    let coord = ExclusiveCollectorCoordinator::new();
    let app = host_key("feishu-mcp", "open.feishu.cn", "feishu_app", "cli_a1b2c3");
    let k1 = instance_key("feishu-main", 7);
    let k2 = instance_key("feishu-alt", 8);

    let push1 = coord.acquire_standard_push(&app, &k1).unwrap();
    assert_eq!(push1.generation(), 1);
    push1.mark_stop_unconfirmed();
    assert!(coord.is_stop_unconfirmed(&app));
    assert!(matches!(
        coord.acquire_standard_push(&app, &k1),
        Err(ExclusiveLeaseError::StopUnconfirmed)
    ));
    assert!(matches!(
        coord.acquire_standard_push(&app, &k2),
        Err(ExclusiveLeaseError::StopUnconfirmed)
    ));

    // Wrong generation is rejected; exact generation clears cleanly.
    assert!(!coord.confirm_unconfirmed_stop(&app, 999));
    assert!(coord.is_stop_unconfirmed(&app));
    assert!(coord.confirm_unconfirmed_stop(&app, 1));
    assert!(!coord.is_stop_unconfirmed(&app));

    let push2 = coord.acquire_standard_push(&app, &k1).unwrap();
    assert_eq!(push2.generation(), 2);
    assert!(push2.release_confirmed());
}

#[test]
fn unsettled_drop_of_push_guard_marks_stop_unconfirmed_fail_closed() {
    let coord = ExclusiveCollectorCoordinator::new();
    let bot = host_key("telegram-mcp", "api.telegram.org", "telegram_bot", "777777");
    let k1 = instance_key("tg-drop", 1);

    // Unsettled Drop of ExclusivePushLeaseGuard MUST transition to StopUnconfirmed.
    {
        let push = coord.acquire_standard_push(&bot, &k1).unwrap();
        assert_eq!(push.generation(), 1);
        // intentionally dropped without calling release_confirmed()
    }
    assert!(coord.is_stop_unconfirmed(&bot));
    assert!(matches!(
        coord.acquire_standard_push(&bot, &k1),
        Err(ExclusiveLeaseError::StopUnconfirmed)
    ));
    // Automatic instance-exit confirmation clears StopUnconfirmed once all holders exited.
    assert_eq!(coord.confirm_unconfirmed_stop_for_instance(&k1), 1);
    assert!(!coord.is_stop_unconfirmed(&bot));

    let next = coord.acquire_standard_push(&bot, &k1).unwrap();
    assert_eq!(next.generation(), 2);
    assert!(next.release_confirmed());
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

    assert!(!h2.release_confirmed());
    assert!(coord.is_stop_unconfirmed(&bot));
    let snap2 = coord.snapshot();
    assert_eq!(snap2[0].active_holders, 0);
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
    assert!(fence.lock_live().is_none());
    assert!(guard.release_confirmed());
}

#[test]
fn mark_stop_unconfirmed_does_not_resurrect_vacant_slot() {
    let coord = ExclusiveCollectorCoordinator::new();
    let bot = host_key("telegram-mcp", "api.telegram.org", "telegram_bot", "666666");
    let k1 = instance_key("tg-vacant", 4);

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

    assert!(!coord.mark_stop_unconfirmed(
        &bot,
        1,
        ExclusiveCollectorMode::StandardPush,
        Some(k1.clone())
    ));
    assert!(!coord.is_stop_unconfirmed(&bot));
    let next = coord.acquire_standard_push(&bot, &k1).unwrap();
    assert_eq!(next.generation(), 2);
    assert!(next.release_confirmed());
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

    tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    assert!(!waiter.is_finished());

    assert!(!h1.release_confirmed());
    tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    assert!(!waiter.is_finished());

    assert!(!h2.release_confirmed());
    let confirmed = tokio::time::timeout(std::time::Duration::from_secs(2), waiter)
        .await
        .expect("waiter must wake and confirm once final holder exits")
        .unwrap();
    assert!(confirmed);
    assert!(!coord.is_stop_unconfirmed(&bot));

    let next = coord.acquire_standard_push(&bot, &k1).unwrap();
    assert_eq!(next.generation(), 2);
    assert!(next.release_confirmed());
}
