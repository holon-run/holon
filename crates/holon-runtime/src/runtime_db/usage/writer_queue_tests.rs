use std::{sync::mpsc, thread, time::Duration};

use anyhow::{Context, Result};
use chrono::Utc;

use super::*;

#[test]
fn usage_writes_serialize_on_writer_queue_and_reads_use_reader_pool() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let db = RuntimeDb::open_and_migrate(
        directory.path().join("state/runtime.sqlite"),
        directory.path().join("state/runtime.lock"),
    )?;
    let now = Utc::now();
    let records = vec![UsageAttemptRecord {
        attempt_id: "attempt-queued".into(),
        agent_id: "agent-a".into(),
        turn_id: Some("turn-a".into()),
        work_item_id: Some("work-a".into()),
        task_id: None,
        round_index: Some(0),
        attempt_index: 1,
        started_at: now,
        provider: "opencode-go".into(),
        endpoint: "default".into(),
        model_id: "kimi-k2".into(),
        model_ref: "opencode-go@default/kimi-k2".into(),
        transport: Some("openai_chat".into()),
        service_tier: None,
        outcome: UsageAttemptOutcome::Success,
        failure_category: None,
        token_usage: Some(UsageTokenCounts {
            uncached_input_tokens: 42,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            output_tokens: 1,
            reasoning_tokens: None,
        }),
        trace_id: None,
        span_id: None,
    }];

    // Hold the RuntimeDbWriteQueue turn without opening a SQLite write lock:
    // an unserialized writer opening its own connection would finish immediately,
    // while `append_usage_attempts` must wait behind the active queue turn.
    // Dropping `release_tx` on unwind also unblocks `holder` automatically.
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let writer = db.writer.clone();
    let holder = thread::spawn(move || -> Result<()> {
        writer.append_wait(|_connection| {
            let _ = entered_tx.send(());
            let _ = release_rx.recv_timeout(Duration::from_secs(5));
            Ok(())
        })
    });

    entered_rx
        .recv_timeout(Duration::from_secs(5))
        .context("holder did not enter RuntimeDbWriteQueue")?;
    let db_appender = db.clone();
    let appender = thread::spawn(move || db_appender.append_usage_attempts(&records));
    thread::sleep(Duration::from_millis(30));
    assert!(
        !appender.is_finished(),
        "append_usage_attempts must wait on RuntimeDbWriteQueue behind an active writer turn"
    );
    let _ = release_tx.send(());
    holder.join().expect("holder thread")?;
    appender.join().expect("appender thread")?;

    let checkouts_before = db.reader_pool_stats_for_tests().checkout_attempts;
    assert_eq!(db.usage_attempt_count(Some("agent-a"))?, 1);
    let day = now.date_naive();
    assert_eq!(db.usage_daily_totals(Some("agent-a"), day, day)?.len(), 1);
    assert!(
        db.reader_pool_stats_for_tests().checkout_attempts >= checkouts_before + 2,
        "usage queries must read through RuntimeDbReaderPool"
    );
    Ok(())
}
