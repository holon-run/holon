use super::*;
#[tokio::test]
async fn cancelling_waiter_keeps_physical_writer_and_closing_join() -> Result<()> {
    let resources = Arc::new(ContextResources::default());
    let writer = resources.begin_write()?;
    let (send, receive) = std::sync::mpsc::channel();
    let kernel = tokio::task::spawn_blocking(move || {
        let _writer = writer;
        receive.recv().unwrap();
    });
    let waiter = tokio::spawn(async move { kernel.await });
    waiter.abort();
    resources.begin_close()?;
    assert!(resources.begin_write().is_err());
    assert!(resources.ready().is_err());
    assert!(tokio::time::timeout(
        std::time::Duration::from_millis(20),
        resources.join_writers()
    )
    .await
    .is_err());
    send.send(())?;
    resources.join_writers().await?;
    Ok(())
}
