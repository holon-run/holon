use crate::runtime_db::RuntimeDb;
use anyhow::{Context, Result};
use fs2::FileExt;
use sha2::{Digest, Sha256};
use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use std::time::Duration;

const STRIPE_COUNT: u8 = 64;

/// Keep the returned file alive through filesystem cleanup and recording its
/// outcome. This lock is independent of the runtime DB maintenance lock.
pub(super) async fn lock_task_worktree_settlement(db: &RuntimeDb, task_id: &str) -> Result<File> {
    let db_path = db.path().to_owned();
    let task_id = task_id.to_owned();
    let (path, file) = tokio::task::spawn_blocking(move || open_stripe(&db_path, &task_id))
        .await
        .context("join task worktree settlement lock open")??;
    wait_for_lock(&path, &file).await?;
    Ok(file)
}

fn open_stripe(db_path: &Path, task_id: &str) -> Result<(PathBuf, File)> {
    // Keep this mapping stable across processes and runtime versions.
    let stripe = Sha256::digest(task_id.as_bytes())[0] % STRIPE_COUNT;
    let db_path = db_path
        .canonicalize()
        .with_context(|| format!("canonicalize runtime db {}", db_path.display()))?;
    let mut name = db_path
        .file_name()
        .context("runtime db has no file name")?
        .to_owned();
    name.push(format!(".task-worktree-settlement.{stripe:02x}.lock"));
    let path = db_path.with_file_name(name);
    // Never unlink or replace a stripe: processes may still hold or be
    // waiting on its inode. Closing the file (even on process exit) unlocks it.
    let mut options = OpenOptions::new();
    options.create(true).truncate(false).read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(holon_domain::private_fs::PRIVATE_FILE_MODE);
    }
    let file = options
        .open(&path)
        .with_context(|| format!("open task worktree settlement lock {}", path.display()))?;
    Ok((path, file))
}

async fn wait_for_lock(path: &Path, file: &File) -> Result<()> {
    let mut delay = Duration::from_millis(10);
    let max_delay = Duration::from_millis(250);
    let contended = fs2::lock_contended_error().raw_os_error();
    loop {
        match FileExt::try_lock_exclusive(file) {
            Ok(()) => return Ok(()),
            Err(error) if error.raw_os_error() == contended => {}
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("lock task worktree settlement {}", path.display()))
            }
        }
        // Contention parks the async task, not a blocking-pool worker.
        tokio::time::sleep(delay).await;
        delay = (delay * 2).min(max_delay);
    }
}

#[cfg(all(test, holon_lib_test_shard = "a"))]
mod tests;
