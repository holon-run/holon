use super::super::tests::{build_host, insert_persisted_binding, write_config};
use super::*;
use serde_json::json;

#[tokio::test(start_paused = true)]
async fn one_notice_across_flaps_and_ack_until_progress_or_stable_idle() {
    let tmp = tempfile::tempdir().unwrap();
    write_config(
        tmp.path(),
        json!({
            "instances":{"tg":{"enabled":true,"transport":"stdio","program":"fake"}},
            "bindings":[{"agent_id":"default","connector_id":"tg",
                "events":[{"event_name":"telegram.bot.updates","allowed_delivery":["push"]}],
                "tools":[]}]
        }),
    );
    let host = build_host(tmp.path());
    host.mount_inbox_with_config(holon_inbox::InboxConfig {
        max_unread_count: 1,
        ..Default::default()
    })
    .await
    .unwrap();
    let binding = insert_persisted_binding(
        &host,
        "default",
        "tg",
        "telegram.bot.updates",
        "push",
        Default::default(),
        Some("checkpoint"),
    )
    .await;
    let key = Key::new("default", &binding.spec.binding_id, binding.generation);
    let config = binding.spec.config;
    let sub: PersistedMcpSubscriptionConfig = serde_json::from_value(config.clone()).unwrap();
    let scope_key = key.clone();
    host.with_inbox(move |store| {
        store.set_mcp_subscription_failure(
            BindingScope {
                owner_agent_id: &scope_key.owner,
                binding_id: &scope_key.id,
                generation: scope_key.generation,
            },
            "secret",
            None,
            Utc::now(),
        )
    })
    .await
    .unwrap();
    let rounds = &host.inner.mcp_host.server_host.inner.recovery_notices;
    let window = Duration::from_secs(60);
    let tick = |id| check(&host, key.clone(), id, sub.clone(), config.clone(), window);
    let first = rounds.begin(&key).unwrap();
    rounds.online(&key);
    tokio::time::advance(window / 2).await;
    assert!(tick(first).await.unwrap().is_some());
    rounds.disconnected(&key, window);
    assert!(rounds.begin(&key).is_none());
    tokio::time::advance(window / 2).await;
    tick(first).await.unwrap();
    assert_eq!(
        host.with_inbox(|s| s.ack_through("default", 1, Utc::now()))
            .await
            .unwrap(),
        1
    );
    tick(first).await.unwrap();
    assert_eq!(
        host.with_inbox(|s| Ok(s.agent_status("default")?.head_position))
            .await
            .unwrap(),
        1
    );
    rounds.online(&key);
    tokio::time::advance(window).await;
    assert!(tick(first).await.unwrap().is_none());
    let next = rounds.begin(&key).unwrap();
    tick(next).await.unwrap();
    rounds.progress(&key);
    let failed = rounds.begin(&key).unwrap();
    assert!(tick(failed).await.is_err());
    host.with_inbox(|s| s.ack_through("default", 2, Utc::now()))
        .await
        .unwrap();
    tick(failed).await.unwrap();
    rounds.progress(&key);
    let recovered = rounds.begin(&key).unwrap();
    assert!(tick(recovered).await.is_err());
    rounds.progress(&key);
    host.with_inbox(|s| s.ack_through("default", 3, Utc::now()))
        .await
        .unwrap();
    assert!(tick(recovered).await.unwrap().is_none());
    assert_eq!(
        host.with_inbox(|s| Ok(s.agent_status("default")?.head_position))
            .await
            .unwrap(),
        3
    );
}
