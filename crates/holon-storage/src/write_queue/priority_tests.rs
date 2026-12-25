use super::*;
use std::sync::{Arc, Barrier, Condvar, Mutex};

fn open_test_writer() -> Result<(tempfile::TempDir, RuntimeDbWriter, PathBuf)> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().canonicalize()?.join("runtime.sqlite");
    let connection = Connection::open(&path)?;
    connection.execute_batch(
        "CREATE TABLE order_log (
            seq INTEGER PRIMARY KEY AUTOINCREMENT,
            label TEXT NOT NULL
        );",
    )?;
    let writer = RuntimeDbWriter::open_starting(
        path.clone(),
        connection,
        &crate::diagnostics::NO_DIAGNOSTICS,
    )?;
    Ok((temp, writer, path))
}

fn wait_for_queued_counts(
    writer: &RuntimeDbWriter,
    expected_control: usize,
    expected_normal: usize,
) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        {
            let guard = writer
                .state
                .queue
                .state
                .lock()
                .map_err(|_| anyhow!("write queue mutex poisoned"))?;
            if guard.control_waiters.len() >= expected_control
                && guard.normal_waiters.len() >= expected_normal
            {
                return Ok(());
            }
        }
        if Instant::now() >= deadline {
            anyhow::bail!(
                "timed out waiting for queued waiters (expected control={}, normal={})",
                expected_control,
                expected_normal
            );
        }
        thread::sleep(Duration::from_millis(5));
    }
}

fn read_order_log(path: &Path) -> Result<Vec<String>> {
    let conn = Connection::open(path)?;
    let mut stmt = conn.prepare("SELECT label FROM order_log ORDER BY seq ASC")?;
    let rows = stmt
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

#[test]
fn control_interactive_jumps_ahead_of_queued_normal_writes() -> Result<()> {
    let (_temp, writer, path) = open_test_writer()?;
    let holder_started = Arc::new(Barrier::new(2));
    let release = Arc::new((Mutex::new(false), Condvar::new()));

    let holder_writer = writer.clone();
    let holder_started_clone = Arc::clone(&holder_started);
    let release_clone = Arc::clone(&release);
    let holder = thread::spawn(move || -> Result<()> {
        holder_writer.append_wait_with_context(
            RuntimeDbWriteContext::sync("priority_test", "holder"),
            move |tx| {
                tx.execute("INSERT INTO order_log (label) VALUES ('holder')", [])?;
                holder_started_clone.wait();
                let (lock, cvar) = &*release_clone;
                let mut released = lock.lock().unwrap();
                while !*released {
                    released = cvar.wait(released).unwrap();
                }
                Ok(())
            },
        )
    });

    holder_started.wait();

    let mut handles = Vec::new();
    for idx in 1..=2 {
        let w = writer.clone();
        handles.push(thread::spawn(move || -> Result<()> {
            let label = format!("normal-{idx}");
            w.append_wait_with_context(
                RuntimeDbWriteContext::sync("priority_test", "normal"),
                move |tx| {
                    tx.execute("INSERT INTO order_log (label) VALUES (?1)", [&label])?;
                    Ok(())
                },
            )
        }));
        // Wait for each normal waiter to enqueue before spawning the next so FIFO order is deterministic.
        wait_for_queued_counts(&writer, 0, idx)?;
    }

    let control_writer = writer.clone();
    handles.push(thread::spawn(move || -> Result<()> {
        control_writer.append_wait_with_context(
            RuntimeDbWriteContext::sync("priority_test", "control").with_control_priority(),
            |tx| {
                tx.execute("INSERT INTO order_log (label) VALUES ('control-1')", [])?;
                Ok(())
            },
        )
    }));
    wait_for_queued_counts(&writer, 1, 2)?;

    {
        let (lock, cvar) = &*release;
        *lock.lock().unwrap() = true;
        cvar.notify_all();
    }

    holder.join().map_err(|_| anyhow!("holder panicked"))??;
    for handle in handles {
        handle.join().map_err(|_| anyhow!("waiter panicked"))??;
    }

    let order = read_order_log(&path)?;
    assert_eq!(order, vec!["holder", "control-1", "normal-1", "normal-2"]);
    Ok(())
}

#[test]
fn control_priority_does_not_starve_normal_waiters() -> Result<()> {
    let (_temp, writer, path) = open_test_writer()?;
    let holder_started = Arc::new(Barrier::new(2));
    let release = Arc::new((Mutex::new(false), Condvar::new()));

    let holder_writer = writer.clone();
    let holder_started_clone = Arc::clone(&holder_started);
    let release_clone = Arc::clone(&release);
    let holder = thread::spawn(move || -> Result<()> {
        holder_writer.append_wait_with_context(
            RuntimeDbWriteContext::sync("priority_test", "holder"),
            move |tx| {
                tx.execute("INSERT INTO order_log (label) VALUES ('holder')", [])?;
                holder_started_clone.wait();
                let (lock, cvar) = &*release_clone;
                let mut released = lock.lock().unwrap();
                while !*released {
                    released = cvar.wait(released).unwrap();
                }
                Ok(())
            },
        )
    });

    holder_started.wait();

    let mut handles = Vec::new();
    let normal_writer = writer.clone();
    handles.push(thread::spawn(move || -> Result<()> {
        normal_writer.append_wait_with_context(
            RuntimeDbWriteContext::sync("priority_test", "normal"),
            |tx| {
                tx.execute("INSERT INTO order_log (label) VALUES ('normal-1')", [])?;
                Ok(())
            },
        )
    }));
    wait_for_queued_counts(&writer, 0, 1)?;

    let control_total = (MAX_CONSECUTIVE_CONTROL_TURNS as usize) + 2;
    for idx in 1..=control_total {
        let w = writer.clone();
        handles.push(thread::spawn(move || -> Result<()> {
            let label = format!("control-{idx}");
            w.append_wait_with_context(
                RuntimeDbWriteContext::sync("priority_test", "control").with_control_priority(),
                move |tx| {
                    tx.execute("INSERT INTO order_log (label) VALUES (?1)", [&label])?;
                    Ok(())
                },
            )
        }));
    }
    wait_for_queued_counts(&writer, control_total, 1)?;

    {
        let (lock, cvar) = &*release;
        *lock.lock().unwrap() = true;
        cvar.notify_all();
    }

    holder.join().map_err(|_| anyhow!("holder panicked"))??;
    for handle in handles {
        handle.join().map_err(|_| anyhow!("waiter panicked"))??;
    }

    let order = read_order_log(&path)?;
    assert_eq!(order.len(), 2 + control_total);
    assert_eq!(order[0], "holder");
    let normal_pos = order
        .iter()
        .position(|label| label == "normal-1")
        .context("normal-1 must complete")?;
    assert_eq!(
        normal_pos,
        1 + (MAX_CONSECUTIVE_CONTROL_TURNS as usize),
        "normal waiter must run immediately after MAX_CONSECUTIVE_CONTROL_TURNS control turns; actual order: {order:?}"
    );
    Ok(())
}

#[test]
fn write_context_priority_and_detail_builders() {
    let default_ctx = RuntimeDbWriteContext::sync("runtime", "audit");
    assert_eq!(default_ctx.priority, RuntimeDbWritePriority::Normal);
    assert_eq!(default_ctx.priority.as_str(), "normal");
    assert_eq!(default_ctx.detail.as_deref(), None);
    assert!(default_ctx.detail_field().is_none());

    let control_ctx = default_ctx
        .with_control_priority()
        .with_detail("audit=agent_model_override_set");
    assert_eq!(
        control_ctx.priority,
        RuntimeDbWritePriority::ControlInteractive
    );
    assert_eq!(control_ctx.priority.as_str(), "control_interactive");
    assert_eq!(
        control_ctx.detail.as_deref(),
        Some("audit=agent_model_override_set")
    );
    assert!(control_ctx.detail_field().is_some());
}
