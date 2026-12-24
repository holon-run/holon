use super::*;
#[tokio::test]
async fn physical_kernel_panic_keeps_closing_and_returns_join_failure() -> Result<()> {
    let gate = Arc::new(ContextResources::default());
    let writer = gate.begin_write()?;
    let kernel = tokio::task::spawn_blocking(move || {
        let _writer = writer;
        panic!("controlled original physical kernel failure");
    });
    assert!(kernel.await.is_err());
    gate.begin_close()?;
    assert!(gate.join_writers().await.is_err());
    assert!(gate.begin_write().is_err());
    assert!(gate.ready().is_err());
    Ok(())
}
