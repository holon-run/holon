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

fn sample_attempt(id: &str, now: chrono::DateTime<Utc>) -> UsageAttemptRecord {
    UsageAttemptRecord {
        attempt_id: id.into(),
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
            uncached_input_tokens: 10,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            output_tokens: 2,
            reasoning_tokens: None,
        }),
        trace_id: None,
        span_id: None,
    }
}

#[test]
fn enqueue_usage_attempts_does_not_block_on_writer_queue_and_flushes_on_read_and_drop() -> Result<()>
{
    let directory = tempfile::tempdir()?;
    let db_path = directory.path().join("state/runtime.sqlite");
    let lock_path = directory.path().join("state/runtime.lock");
    let now = Utc::now();

    {
        let db = RuntimeDb::open_and_migrate(&db_path, &lock_path)?;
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

        // `enqueue_usage_attempts` must return immediately without waiting for
        // the occupied writer queue turn.
        for id in ["batch-1", "batch-2", "batch-3"] {
            db.enqueue_usage_attempts(vec![sample_attempt(id, now)])?;
        }
        assert!(
            !holder.is_finished(),
            "holder must still own the active writer turn while usage attempts enqueue"
        );

        let _ = release_tx.send(());
        holder.join().expect("holder thread")?;

        // Immediate read without sleeping for the 250ms batch window must
        // observe all enqueued rows via the read-your-writes flush barrier.
        assert_eq!(db.usage_attempt_count(Some("agent-a"))?, 3);
        let day = now.date_naive();
        let totals = db.usage_daily_totals(Some("agent-a"), day, day)?;
        assert_eq!(totals.len(), 1);
        assert_eq!(totals[0].attempts, 3);
        assert_eq!(totals[0].uncached_input_tokens, 30);

        // Enqueue additional rows and drop `RuntimeDb` without an explicit
        // read/flush to verify `Drop` drains buffered rows before closing `writer`.
        db.enqueue_usage_attempts(vec![
            sample_attempt("drop-4", now),
            sample_attempt("drop-5", now),
        ])?;
    }

    let reopened = RuntimeDb::open_and_migrate(&db_path, &lock_path)?;
    assert_eq!(reopened.usage_attempt_count(Some("agent-a"))?, 5);
    Ok(())
}

#[test]
fn background_usage_batch_retries_transient_fault_and_surfaces_dropped_batch_error_to_later_barriers(
) -> Result<()> {
    let directory = tempfile::tempdir()?;
    let db_path = directory.path().join("state/runtime.sqlite");
    let lock_path = directory.path().join("state/runtime.lock");
    let now = Utc::now();

    {
        let _init = RuntimeDb::open_and_migrate(&db_path, &lock_path)?;
    }
    // Verify `open_for_cli` on an already-initialized database also applies the
    // writer page-cache budget without rerunning migrations.
    {
        let cli_db = RuntimeDb::open_for_cli(&db_path, &lock_path)?;
        let cache_size: i64 = cli_db
            .writer
            .connection_mutex()
            .lock()
            .unwrap()
            .pragma_query_value(None, "cache_size", |row| row.get(0))?;
        assert_eq!(
            cache_size,
            holon_storage::connection::RUNTIME_DB_WRITER_CACHE_SIZE_KIB
        );
    }

    let db = RuntimeDb::open_and_migrate(&db_path, &lock_path)?;

    // 1. Transient failure: wait deterministically until attempt 1 fails and
    //    re-queues the item with `attempts >= 1`, then clear the fault and
    //    verify bounded retry commits the row without data loss.
    db.transaction(|tx| {
        tx.execute_batch(
            "CREATE TABLE usage_fault_gate (remaining_failures INTEGER NOT NULL);
             INSERT INTO usage_fault_gate VALUES (1);
             CREATE TRIGGER fail_once_usage_insert BEFORE INSERT ON usage_attempts
             WHEN (SELECT remaining_failures FROM usage_fault_gate) > 0
             BEGIN
               SELECT RAISE(ABORT, 'transient usage batch write fault');
             END;",
        )?;
        Ok(())
    })?;
    db.enqueue_usage_attempts(vec![sample_attempt("transient-1", now)])?;
    let retry_deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let requeued = db
            .usage_batcher
            .shared
            .state
            .lock()
            .unwrap()
            .pending
            .front()
            .is_some_and(|item| item.attempts >= 1);
        if requeued {
            break;
        }
        assert!(
            std::time::Instant::now() < retry_deadline,
            "worker did not re-queue failed first attempt"
        );
        thread::sleep(Duration::from_millis(5));
    }
    db.transaction(|tx| {
        tx.execute("UPDATE usage_fault_gate SET remaining_failures = 0", [])?;
        Ok(())
    })?;
    assert_eq!(db.usage_attempt_count(Some("agent-a"))?, 1);

    // 2. Persistent background failure during the 250ms timer window (no active
    //    caller waiting in `wait_for_generation`): after bounded retries exhaust
    //    and `flushed_generation` advances past `enqueued_generation`, the next
    //    `flush_usage_attempts` / read barrier must NOT take the silent O(1)
    //    `Ok(())` fast path — it must surface the unreported batch failure.
    db.transaction(|tx| {
        tx.execute("UPDATE usage_fault_gate SET remaining_failures = 99", [])?;
        Ok(())
    })?;
    db.enqueue_usage_attempts(vec![sample_attempt("dropped-2", now)])?;
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while db
        .usage_batcher
        .shared
        .flushed_generation
        .load(std::sync::atomic::Ordering::Acquire)
        < db.usage_batcher
            .shared
            .enqueued_generation
            .load(std::sync::atomic::Ordering::Acquire)
    {
        assert!(
            std::time::Instant::now() < deadline,
            "worker did not settle permanent failure"
        );
        thread::sleep(Duration::from_millis(15));
    }

    let barrier_err = db
        .usage_attempt_count(Some("agent-a"))
        .expect_err("barrier must surface unreported background batch write failure");
    assert!(
        format!("{barrier_err:#}").contains("transient usage batch write fault"),
        "unexpected barrier error: {barrier_err:#}"
    );

    // Once consumed by the barrier and the underlying fault is cleared, future
    // batches flush normally.
    db.transaction(|tx| {
        tx.execute_batch("DROP TRIGGER fail_once_usage_insert; DROP TABLE usage_fault_gate;")?;
        Ok(())
    })?;
    db.enqueue_usage_attempts(vec![sample_attempt("healthy-3", now)])?;
    assert_eq!(db.usage_attempt_count(Some("agent-a"))?, 2);
    Ok(())
}
