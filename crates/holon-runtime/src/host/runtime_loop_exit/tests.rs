use super::*;
fn runtime(home: &std::path::Path) -> Result<RuntimeHandle> {
    RuntimeHandle::new(
        "default",
        home.into(),
        None::<crate::types::WorkspaceEntry>,
        String::new(),
        Arc::new(crate::provider::StubProvider::new("unused")),
        "default".into(),
        crate::context::ContextConfig::default(),
    )
}
#[tokio::test]
async fn original_loop_exit_requires_registered_finished_monitor_and_exact_instance() -> Result<()>
{
    let first_home = tempfile::tempdir()?;
    let first = runtime(first_home.path())?;
    let actual = tokio::spawn(std::future::pending::<()>());
    let original = actual.abort_handle();
    first.register_original_loop_monitor(original.clone())?;
    first
        .retire_instance_locally("fixture original loop exit")
        .await;
    assert!(JoinedRuntimeLoopExit::from_finished_monitor(&first, &original).is_err());
    let foreign = tokio::spawn(async {});
    let wrong = foreign.abort_handle();
    foreign.await?;
    assert!(JoinedRuntimeLoopExit::from_finished_monitor(&first, &wrong).is_err());
    assert!(first.register_original_loop_monitor(wrong).is_err());
    actual.abort();
    let _ = actual.await;
    let proof = JoinedRuntimeLoopExit::from_finished_monitor(&first, &original)?;
    let other_home = tempfile::tempdir()?;
    let other = runtime(other_home.path())?;
    assert!(!proof.matches(&other));
    other
        .retire_instance_locally("fixture other instance")
        .await;
    assert!(other
        .acknowledge_joined_runtime_loop_exit(&proof)
        .await
        .is_err());
    first.acknowledge_joined_runtime_loop_exit(&proof).await?;
    first.acknowledge_joined_runtime_loop_exit(&proof).await?;
    Ok(())
}
