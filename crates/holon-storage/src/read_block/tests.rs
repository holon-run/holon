use std::io;
use std::sync::{Arc, Mutex, MutexGuard};

use super::*;

static THRESHOLD_TEST_LOCK: Mutex<()> = Mutex::new(());

struct ThresholdGuard {
    previous: u64,
}

impl Drop for ThresholdGuard {
    fn drop(&mut self) {
        SLOW_READ_MS.store(self.previous, Ordering::Relaxed);
    }
}

fn override_threshold(ms: u64) -> (MutexGuard<'static, ()>, ThresholdGuard) {
    let lock = THRESHOLD_TEST_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let previous = SLOW_READ_MS.load(Ordering::Relaxed);
    SLOW_READ_MS.store(ms, Ordering::Relaxed);
    (lock, ThresholdGuard { previous })
}

fn capture_logs(f: impl FnOnce()) -> String {
    #[derive(Clone)]
    struct LogWriter(Arc<Mutex<Vec<u8>>>);

    impl io::Write for LogWriter {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    let output = Arc::new(Mutex::new(Vec::new()));
    let writer_output = output.clone();
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_writer(move || LogWriter(writer_output.clone()))
        .finish();
    tracing::subscriber::with_default(subscriber, f);
    let bytes = output.lock().unwrap().clone();
    String::from_utf8(bytes).unwrap()
}

#[test]
fn slow_read_threshold_parsing_defaults_and_disables() {
    assert_eq!(parse_slow_read_ms(None), DEFAULT_SLOW_READ_MS);
    assert_eq!(parse_slow_read_ms(Some("")), DEFAULT_SLOW_READ_MS);
    assert_eq!(
        parse_slow_read_ms(Some("not-a-number")),
        DEFAULT_SLOW_READ_MS
    );
    assert_eq!(parse_slow_read_ms(Some(" 250 ")), 250);
    assert_eq!(parse_slow_read_ms(Some("0")), 0);
}

#[test]
fn sql_summary_collapses_whitespace_and_truncates() {
    assert_eq!(
        summarize_sql("SELECT   data_json\n  FROM audit_events\tLIMIT ?1"),
        "SELECT data_json FROM audit_events LIMIT ?1"
    );
    let summary = summarize_sql(&"x".repeat(MAX_LOGGED_SQL_CHARS + 32));
    assert_eq!(summary.chars().count(), MAX_LOGGED_SQL_CHARS + 1);
    assert!(summary.ends_with('…'));
}

#[test]
fn slow_read_logging_reports_over_threshold_and_silences_fast_reads() {
    let origin = ReadOrigin {
        file: "src/runtime_db/repositories.rs",
        line: 5085,
        label: Some("http.events.page"),
    };
    let (_lock, _threshold) = override_threshold(100);
    let block_logs = capture_logs(|| {
        record_read_block(
            origin,
            ReaderPoolRole::Ordinary,
            Duration::from_millis(20),
            Duration::from_millis(1_500),
        );
    });
    for expected in [
        "slow runtime db read",
        r#"origin_file="src/runtime_db/repositories.rs""#,
        "origin_line=5085",
        "checkout_ms=20",
        "operation_ms=1500",
    ] {
        assert!(
            block_logs.contains(expected),
            "case=slow_read_block: {block_logs}"
        );
    }

    let sql_logs = capture_logs(|| {
        let _context = ReadContextGuard::enter(origin, Some(ReaderPoolRole::Ordinary));
        profile_statement(
            "SELECT   data_json\nFROM audit_events",
            Duration::from_millis(1_500),
        );
    });
    for expected in [
        "slow sqlite statement",
        "sql=SELECT data_json FROM audit_events",
        r#"read="http.events.page""#,
        r#"pool_role="ordinary""#,
        "origin_line=5085",
        "elapsed_ms=1500",
    ] {
        assert!(
            sql_logs.contains(expected),
            "case=slow_sql_statement: {sql_logs}"
        );
    }

    SLOW_READ_MS.store(1_000, Ordering::Relaxed);
    let quiet_logs = capture_logs(|| {
        profile_statement("SELECT 1", Duration::from_millis(10));
        record_read_block(
            ReadOrigin::UNKNOWN,
            ReaderPoolRole::Ordinary,
            Duration::from_millis(1),
            Duration::from_millis(10),
        );
    });
    assert!(
        !quiet_logs.contains("slow sqlite statement"),
        "case=silent: {quiet_logs}"
    );
    assert!(
        !quiet_logs.contains("slow runtime db read"),
        "case=silent: {quiet_logs}"
    );
}

#[test]
fn read_context_nests_label_and_origin() {
    let _label = ReadContextGuard::enter(ReadOrigin::UNKNOWN.with_label("http.tasks.list"), None);
    assert_eq!(current_label(), Some("http.tasks.list"));
    {
        let origin = ReadOrigin {
            file: "src/a.rs",
            line: 7,
            label: None,
        }
        .inherit_label();
        let _reader = ReadContextGuard::enter(origin, Some(ReaderPoolRole::Ordinary));
        let context = current_context().expect("context");
        assert_eq!(context.origin.label, Some("http.tasks.list"));
        assert_eq!(context.origin.line, 7);
        assert_eq!(context.role, Some(ReaderPoolRole::Ordinary));
    }
    let context = current_context().expect("context");
    assert_eq!(context.origin.label, Some("http.tasks.list"));
    assert_eq!(context.origin.line, 0);
    assert_eq!(context.role, None);
}

#[test]
fn failed_checkout_reports_entry_and_role_without_operation_time() {
    let (_lock, _threshold) = override_threshold(100);
    let origin = ReadOrigin::from_location(Location::caller()).with_label("notifications.pending");
    let logs = capture_logs(|| {
        record_checkout_failure(
            origin,
            ReaderPoolRole::Ordinary,
            ReaderPoolOutcome::Timeout,
            Duration::from_millis(30),
        );
    });
    for expected in [
        "runtime db read checkout failed",
        r#"read="notifications.pending""#,
        r#"pool_role="ordinary""#,
        "outcome=Timeout",
        "checkout_ms=30",
    ] {
        assert!(logs.contains(expected), "{logs}");
    }
    assert!(!logs.contains("operation_ms"), "{logs}");
}

#[tokio::test(flavor = "current_thread")]
async fn blocking_read_runs_off_async_worker_with_thread_local_scope() {
    let started = Instant::now();
    let read = run_blocking("test.off_worker", Duration::from_secs(30), || {
        let origin = current_context().expect("worker read context").origin;
        assert_eq!(origin.label, Some("test.off_worker"));
        assert_eq!(origin.file, file!());
        assert_ne!(origin.line, 0);
        let deadline = current_scope().map(|scope| scope.deadline());
        std::thread::sleep(Duration::from_millis(150));
        Ok(deadline)
    });
    let mut read = std::pin::pin!(read);
    let timer = tokio::time::sleep(Duration::from_millis(20));
    tokio::pin!(timer);
    // On a single-threaded runtime this timer can only fire while the read
    // sleeps on the blocking pool.
    tokio::select! {
        () = &mut timer => {}
        result = &mut read => panic!("blocking read completed inline: {result:?}"),
    }
    let observed = read
        .await
        .expect("blocking read")
        .expect("read scope inside blocking closure");
    assert!(started.elapsed() >= Duration::from_millis(150));
    assert!(observed > Instant::now());
    assert!(current_scope().is_none(), "scope leaked to the caller");
}
