use super::*;

#[tokio::test]
async fn task_result_wake_coordinator_is_joined_during_host_shutdown() -> anyhow::Result<()> {
    let (_home, host) = test_host_with_reply("ignored");
    let _runtime = host.default_runtime().await?;
    host.ensure_task_result_wake_coordinator(&tokio::runtime::Handle::current());

    assert!(host
        .inner
        .task_result_wake_coordinator
        .lock()
        .expect("task-result wake coordinator mutex poisoned")
        .is_some());
    assert!(!host.inner.task_result_wake_token.is_cancelled());

    host.shutdown().await?;

    assert!(host.inner.task_result_wake_token.is_cancelled());
    assert!(host
        .inner
        .task_result_wake_coordinator
        .lock()
        .expect("task-result wake coordinator mutex poisoned")
        .is_none());
    Ok(())
}
