use std::time::Duration;

use anyhow::Result;

#[test]
fn preparation_read_returns_the_lease_after_callback_failure() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let mut db = crate::runtime_db::RuntimeDb::open_and_migrate(
        temp.path().join("runtime.sqlite"),
        temp.path().join("runtime.lock"),
    )?;
    db.configure_reader_pool_for_tests(1, Duration::from_millis(250))?;
    let error = db
        .read_for_preparation::<()>(|_| anyhow::bail!("preparation read failed"))
        .expect_err("callback failure must propagate");
    assert_eq!(error.to_string(), "preparation read failed");
    db.read_for_preparation(|tx| {
        assert!(!tx.is_autocommit());
        Ok(tx.query_row("SELECT 7", [], |row| row.get::<_, i64>(0))?)
    })
    .map(|value| assert_eq!(value, 7))?;
    assert_eq!(db.preparation_pool_stats_for_tests().connections_opened, 1);
    Ok(())
}
