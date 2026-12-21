use super::*;

#[tokio::test]
async fn abandoned_startup_closes_its_waiters_and_cannot_adopt_a_later_batch() -> Result<()> {
    let gate = StartupDispatch::default();
    assert!(gate.wait().await?);
    let first = gate.begin()?;
    assert!(gate.begin().is_err());
    let wait = gate.wait();
    tokio::pin!(wait);
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(10), &mut wait)
            .await
            .is_err()
    );
    drop(first);
    let second = gate.begin()?;
    second.finish(true);
    assert!(!wait.await?, "the first wait retains its failed batch");
    assert!(gate.wait().await?);
    Ok(())
}
