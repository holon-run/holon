use super::*;
use crate::runtime_db::task_worktree_settlement::{
    TaskWorktreeIntentWrite, TaskWorktreeSettlementBinding,
};
use std::future::{poll_fn, Future};
use std::io::Write;
use std::process::Stdio;
use std::task::Poll;
use tokio::io::AsyncBufReadExt;

#[tokio::test]
async fn settlement_lock_serializes_two_processes() -> Result<()> {
    const CHILD_DB: &str = "HOLON_TEST_TASK_WORKTREE_SETTLEMENT_LOCK_DB";
    const CONTENDED: &str = "settlement follower has observed contention";
    const TASK: &str = "task-1";
    let binding = TaskWorktreeSettlementBinding {
        parent_id: "parent".into(),
        parent_incarnation: 1,
        task_id: TASK.into(),
        child_id: "child".into(),
        child_incarnation: 1,
        execution_root_id: "root".into(),
        nonce: uuid::Uuid::from_u128(1),
    };
    let outcome = serde_json::json!({"cleanup_status": "cleaned"});
    if let Some(path) = std::env::var_os(CHILD_DB) {
        let path = PathBuf::from(path);
        let db = RuntimeDb::open_for_cli(&path, path.with_extension("lock"))?;
        let (path, file) = open_stripe(db.path(), TASK)?;
        let mut follower = std::pin::pin!(wait_for_lock(&path, &file));
        // The first poll attempts the OS lock before yielding. Signal
        // only after it has seen contention, with the leader still alive.
        let first = poll_fn(|cx| Poll::Ready(follower.as_mut().poll(cx))).await;
        assert!(first.is_pending(), "follower did not wait for leader");
        println!("{CONTENDED}");
        std::io::stdout().flush()?;
        follower.await?;
        assert!(matches!(
            db.task_worktree_settlements().write_intent(&binding)?,
            TaskWorktreeIntentWrite::ExistingOutcome(observed) if observed == outcome
        ));
        return Ok(());
    }

    let temp = tempfile::tempdir()?;
    let path = temp.path().join("runtime.db");
    let db = RuntimeDb::open_and_migrate(&path, path.with_extension("lock"))?;
    let leader = lock_task_worktree_settlement(&db, TASK).await?;
    assert!(matches!(
        db.task_worktree_settlements().write_intent(&binding)?,
        TaskWorktreeIntentWrite::Inserted
    ));
    let (_, module) = module_path!().split_once("::").unwrap();
    let mut child = tokio::process::Command::new(std::env::current_exe()?)
        .arg("--exact")
        .arg(format!(
            "{module}::settlement_lock_serializes_two_processes"
        ))
        .arg("--nocapture")
        .env(CHILD_DB, &path)
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let mut lines = tokio::io::BufReader::new(child.stdout.take().unwrap()).lines();
    tokio::time::timeout(Duration::from_secs(30), async {
        while let Some(line) = lines.next_line().await? {
            if line.contains(CONTENDED) {
                return Ok(());
            }
        }
        anyhow::bail!("follower exited without observing contention")
    })
    .await
    .context("follower did not report contention")??;
    db.task_worktree_settlements()
        .write_outcome(&binding, &outcome)?;
    drop(leader);
    assert!(
        tokio::time::timeout(Duration::from_secs(30), child.wait())
            .await
            .context("follower did not progress after leader released the lock")??
            .success(),
        "follower failed to acquire the lock"
    );
    Ok(())
}
