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

    // Once stop is confirmed, Push can acquire monotonic generation 2.
    coord.confirm_unconfirmed_stop(&app);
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
