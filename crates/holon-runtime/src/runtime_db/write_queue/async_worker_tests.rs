use std::{
    sync::{mpsc, Arc},
    thread,
    time::Duration,
};

use anyhow::{Context, Result};

use super::RuntimeDbWriteContext;

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn borrowed_sql_callbacks_keep_their_thread_and_leave_the_async_worker_available(
) -> Result<()> {
    for mode in [
        "pooled",
        "preparation",
        "recovery",
        "append",
        "context",
        "once",
    ] {
        let home = tempfile::tempdir()?;
        let db = crate::runtime_db::RuntimeDb::open_and_migrate(
            home.path().join("runtime.sqlite"),
            home.path().join("runtime.lock"),
        )?;
        let writer = db.writer.clone();
        let entered = Arc::new(tokio::sync::Notify::new());
        let observed = entered.clone();
        let (release, wait) = mpsc::channel();
        let callback = tokio::spawn(async move {
            let original_thread = thread::current().id();
            let original_scope = std::cell::Cell::new(7);
            let borrowed = &original_scope;
            let progress = || -> Result<()> {
                assert_eq!(thread::current().id(), original_thread);
                assert_eq!(borrowed.get(), 7);
                observed.notify_one();
                wait.recv_timeout(Duration::from_secs(3))
                    .context("async probe could not progress while SQL callback was waiting")?;
                borrowed.set(8);
                Ok(())
            };
            match mode {
                "pooled" => db.with_read(|_| progress()),
                "preparation" => db.read_for_preparation(|_| progress()),
                "recovery" => db.recovery_transaction_once(|_| progress()),
                "append" => writer.append_wait(|_| progress()),
                "context" => writer.append_wait_with_context(
                    RuntimeDbWriteContext::sync("worker_probe", "probe"),
                    |_| progress(),
                ),
                "once" => writer.append_wait_once(|_| progress()),
                _ => unreachable!(),
            }?;
            assert_eq!(original_scope.get(), 8);
            Ok::<_, anyhow::Error>(())
        });
        let probe = tokio::spawn(async move {
            entered.notified().await;
            release
                .send(())
                .context("original callback ended before async probe ran")
        });
        probe.await??;
        callback.await??;
    }
    Ok(())
}
