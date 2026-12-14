use std::{
    future::{pending, Future},
    io::{self, Write},
    sync::{Arc, Mutex},
    task::{Context, Poll},
};

use futures_util::{task::noop_waker_ref, FutureExt};

use super::*;

struct LogWriter(Arc<Mutex<Vec<u8>>>);

impl Write for LogWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn capture_logs(f: impl FnOnce()) -> String {
    let output = Arc::new(Mutex::new(Vec::new()));
    let writer_output = output.clone();
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_target(false)
        .with_writer(move || LogWriter(writer_output.clone()))
        .finish();
    tracing::subscriber::with_default(subscriber, f);
    let bytes = output.lock().unwrap().clone();
    String::from_utf8(bytes).unwrap()
}

fn observation() -> StartupObservation {
    StartupObservation::with_id("startup-test".to_string()).for_agent("agent-test", Some(7))
}

fn assert_phase_pair(output: &str, phase: &str, outcome: &str) {
    let lines: Vec<_> = output.lines().collect();
    assert_eq!(lines.len(), 2, "{output}");
    for line in &lines {
        assert!(line.contains("startup_id=startup-test"), "{line}");
        assert!(line.contains("agent_id=\"agent-test\""), "{line}");
        assert!(line.contains("generation=7"), "{line}");
        assert!(line.contains(&format!("phase=\"{phase}\"")), "{line}");
        assert!(line.contains("elapsed_ms="), "{line}");
    }
    assert!(lines[0].contains("state=\"started\""), "{output}");
    assert!(lines[0].contains("outcome=\"pending\""), "{output}");
    assert!(lines[1].contains("state=\"finished\""), "{output}");
    assert!(
        lines[1].contains(&format!("outcome=\"{outcome}\"")),
        "{output}"
    );
}

#[test]
fn synchronous_success_records_correlated_start_and_finish() {
    let output = capture_logs(|| {
        let result = observation().observe_sync("sync.success", || Ok(42));
        assert_eq!(result.unwrap(), 42);
    });
    assert!(!output.contains("state=\"counters\""), "{output}");
    assert_phase_pair(&output, "sync.success", "ok");
}

#[test]
fn asynchronous_success_records_correlated_start_and_finish() {
    let output = capture_logs(|| {
        let observation = observation();
        let result = observation
            .observe("async.success", async { Ok(42) })
            .now_or_never()
            .expect("ready observation");
        assert_eq!(result.unwrap(), 42);
    });
    assert_phase_pair(&output, "async.success", "ok");
}

#[test]
fn inherited_test_hook_gates_real_future_with_agent_and_phase_context() {
    let gate = Arc::new(tokio::sync::Notify::new());
    let events = Arc::new(Mutex::new(Vec::new()));
    let hook_gate = gate.clone();
    let hook_events = events.clone();
    let observation = StartupObservation::with_id("startup-test".to_string())
        .with_test_hook(Arc::new(move |observation, phase| {
            let gate = hook_gate.clone();
            let events = hook_events.clone();
            Box::pin(async move {
                assert_eq!(observation.startup_id, "startup-test");
                assert_eq!(observation.agent_id.as_deref(), Some("agent-test"));
                assert_eq!(observation.generation, Some(7));
                assert_eq!(phase, "runtime.bootstrap.tasks");
                events.lock().unwrap().push("hook-started");
                gate.notified().await;
                events.lock().unwrap().push("hook-finished");
                Ok(())
            })
        }))
        .for_agent("agent-test", Some(7));

    let output = capture_logs(|| {
        let mut future = Box::pin(observation.observe("runtime.bootstrap.tasks", async {
            events.lock().unwrap().push("future-polled");
            Ok(42)
        }));
        let mut context = Context::from_waker(noop_waker_ref());
        assert!(matches!(future.as_mut().poll(&mut context), Poll::Pending));
        assert_eq!(*events.lock().unwrap(), vec!["hook-started"]);

        gate.notify_one();
        assert!(matches!(
            future.as_mut().poll(&mut context),
            Poll::Ready(Ok(42))
        ));
        assert_eq!(
            *events.lock().unwrap(),
            vec!["hook-started", "hook-finished", "future-polled"]
        );
    });
    assert_phase_pair(&output, "runtime.bootstrap.tasks", "ok");
}

#[test]
fn test_hook_error_preserves_error_without_polling_future_or_logging_secret() {
    let secret = "token=private-hook-startup-test-secret";
    let real_future_polled = std::cell::Cell::new(false);
    let output = capture_logs(|| {
        let observation = observation().with_test_hook(Arc::new(move |_, _| {
            Box::pin(async move {
                Err(
                    anyhow::Error::new(io::Error::new(io::ErrorKind::PermissionDenied, secret))
                        .context("private hook context"),
                )
            })
        }));
        let result: Result<()> = observation
            .observe("runtime.bootstrap.tasks", async {
                real_future_polled.set(true);
                Ok(())
            })
            .now_or_never()
            .expect("ready hook error");
        let error = result.unwrap_err();
        assert_eq!(error.to_string(), "private hook context");
        assert_eq!(error.root_cause().to_string(), secret);
        assert_eq!(
            error.downcast_ref::<io::Error>().unwrap().kind(),
            io::ErrorKind::PermissionDenied
        );
        assert!(!real_future_polled.get());
    });
    assert_phase_pair(&output, "runtime.bootstrap.tasks", "error");
    assert!(!output.contains(secret), "{output}");
    assert!(!output.contains("private hook context"), "{output}");
}

#[test]
fn cancelled_test_hook_finishes_incomplete_without_polling_real_future() {
    let real_future_polled = std::cell::Cell::new(false);
    let output = capture_logs(|| {
        let observation =
            observation().with_test_hook(Arc::new(|_, _| Box::pin(pending::<Result<()>>())));
        let mut future = Box::pin(observation.observe("runtime.bootstrap.tasks", async {
            real_future_polled.set(true);
            Ok(())
        }));
        let mut context = Context::from_waker(noop_waker_ref());
        assert!(matches!(future.as_mut().poll(&mut context), Poll::Pending));
        drop(future);
        assert!(!real_future_polled.get());
    });
    assert_phase_pair(&output, "runtime.bootstrap.tasks", "incomplete");
}

#[test]
fn synchronous_error_preserves_error_without_logging_secret_text() {
    let secret = "token=private-startup-test-secret";
    let output = capture_logs(|| {
        let result: Result<()> = observation().observe_sync("sync.error", || {
            Err(anyhow::anyhow!(secret).context("private startup context"))
        });
        assert_eq!(result.unwrap_err().root_cause().to_string(), secret);
    });
    assert_phase_pair(&output, "sync.error", "error");
    assert!(output.contains("error_class=\"sync.error\""), "{output}");
    assert!(!output.contains(secret), "{output}");
    assert!(!output.contains("private startup context"), "{output}");
}

#[test]
fn asynchronous_error_preserves_error_without_logging_secret_text() {
    let secret = "token=private-async-startup-test-secret";
    let output = capture_logs(|| {
        let observation = observation();
        let result: Result<()> = observation
            .observe("async.error", async { Err(anyhow::anyhow!(secret)) })
            .now_or_never()
            .expect("ready observation");
        assert_eq!(result.unwrap_err().to_string(), secret);
    });
    assert_phase_pair(&output, "async.error", "error");
    assert!(output.contains("error_class=\"async.error\""), "{output}");
    assert!(!output.contains(secret), "{output}");
}

#[test]
fn cancelled_future_finishes_incomplete_not_ok() {
    let output = capture_logs(|| {
        let observation = observation();
        let mut future = Box::pin(observation.observe("async.cancelled", pending::<Result<()>>()));
        let mut context = Context::from_waker(noop_waker_ref());
        assert!(matches!(future.as_mut().poll(&mut context), Poll::Pending));
        drop(future);
    });
    assert_phase_pair(&output, "async.cancelled", "incomplete");
}

#[test]
fn unfinished_guard_finishes_incomplete_not_ok() {
    let output = capture_logs(|| {
        drop(observation().phase("guard.dropped"));
    });
    assert_phase_pair(&output, "guard.dropped", "incomplete");
}

#[test]
fn scope_aggregates_child_counters_and_reports_unattributed() {
    let output = capture_logs(|| {
        let scope = observation().scope("dur");
        let child = scope.child("child.a");
        child.counters().add_rows_scanned(3);
        child.counters().add_candidates(2);
        child.finish(&Ok::<(), anyhow::Error>(()));
        let child = scope.child("child.b");
        child.counters().record_write_transaction(5);
        child.finish(&Ok::<(), anyhow::Error>(()));
        scope.finish(&Ok::<(), anyhow::Error>(()));
    });
    assert!(output.contains("phase=\"child.a\""), "{output}");
    assert!(output.contains("rows_scanned=3"), "{output}");
    assert!(output.contains("write_tx_count=1"), "{output}");
    assert!(output.contains("max_write_tx_ms=5"), "{output}");
    let scope_line = output
        .lines()
        .find(|line| line.contains("phase=\"dur\"") && line.contains("state=\"counters\""))
        .expect("scope counters line");
    assert!(scope_line.contains("attributed_ms="), "{scope_line}");
    assert!(scope_line.contains("unattributed_ms="), "{scope_line}");
    // The scope folds its children's counters into its own record.
    assert!(scope_line.contains("rows_scanned=3"), "{scope_line}");
    assert!(scope_line.contains("write_tx_count=1"), "{scope_line}");
}

#[test]
fn dropped_child_reports_incomplete_and_folds_into_scope() {
    let output = capture_logs(|| {
        let scope = observation().scope("dur");
        {
            let child = scope.child("child.dropped");
            child.counters().add_skipped(4);
        }
        scope.finish(&Ok::<(), anyhow::Error>(()));
    });
    let child_line = output
        .lines()
        .find(|line| {
            line.contains("phase=\"child.dropped\"") && line.contains("state=\"finished\"")
        })
        .expect("child finished line");
    assert!(
        child_line.contains("outcome=\"incomplete\""),
        "{child_line}"
    );
    let scope_line = output
        .lines()
        .find(|line| line.contains("phase=\"dur\"") && line.contains("state=\"counters\""))
        .expect("scope counters line");
    assert!(scope_line.contains("skipped=4"), "{scope_line}");
}

#[test]
fn controlled_clock_tracks_nested_scopes_aggregated_stages_and_unattributed_time() {
    let clock = ManualStartupClock::new();
    let obs = StartupObservation::with_id("startup-clock".to_string()).with_clock(clock.clone());
    let mut summary = StartupPhaseSummary::default();
    let output = capture_logs(|| {
        let durable = obs.scope("durable_reconcile");
        clock.advance_ms(3); // unattributed preamble

        let recovery = durable.child("startup_recovery_tx");
        clock.advance_ms(7);
        recovery
            .counters()
            .record_write_transaction(recovery.elapsed_ms());
        recovery.counters().add_batches(4);
        recovery.counters().add_queue_entries_changed(4);
        recovery.finish(&Ok::<(), anyhow::Error>(()));

        clock.advance_ms(2); // unattributed gap

        let settlement = durable.child_scope("startup_checkpoint_settlement");
        clock.advance_ms(1); // unattributed inside settlement

        let discovery = settlement.child_counted("startup_checkpoint_discovery");
        clock.advance_ms(4);
        discovery.counters().unwrap().add_candidates(3);
        discovery.counters().unwrap().add_rows_scanned(5);
        discovery.finish(&Ok::<(), anyhow::Error>(()));

        let mut select_stage = AggregatedStartupStage::new("startup_checkpoint_select");
        let mut finish_stage = AggregatedStartupStage::new("startup_checkpoint_finish");

        // Item 1: select 2ms, finish 11ms
        let t = settlement.observation().now();
        clock.advance_ms(2);
        select_stage.record_attempt(settlement.observation().elapsed_us(t), true);
        let t = settlement.observation().now();
        clock.advance_ms(11);
        let d = settlement.observation().elapsed_us(t);
        finish_stage.record_attempt(d, true);
        finish_stage.counters().add_settled(1);
        finish_stage.counters().add_checkpoints(1);
        finish_stage.counters().add_batches(1);
        finish_stage.counters().record_write_transaction(d / 1000);

        // Item 2: select 8ms -> skipped
        let t = settlement.observation().now();
        clock.advance_ms(8);
        select_stage.record_attempt(settlement.observation().elapsed_us(t), true);
        select_stage.counters().add_skipped(1);

        // Unattributed loop overhead inside settlement
        clock.advance_ms(2);

        // Item 3: select 5ms, finish 4ms
        let t = settlement.observation().now();
        clock.advance_ms(5);
        select_stage.record_attempt(settlement.observation().elapsed_us(t), true);
        let t = settlement.observation().now();
        clock.advance_ms(4);
        let d = settlement.observation().elapsed_us(t);
        finish_stage.record_attempt(d, true);
        finish_stage.counters().add_settled(1);
        finish_stage.counters().add_checkpoints(1);
        finish_stage.counters().add_batches(1);
        finish_stage.counters().record_write_transaction(d / 1000);

        select_stage.flush_into(&settlement);
        finish_stage.flush_into(&settlement);

        let final_read = settlement.child_counted("startup_checkpoint_final_read");
        clock.advance_ms(6);
        final_read.counters().unwrap().add_rows_scanned(5);
        final_read.finish(&Ok::<(), anyhow::Error>(()));

        let settlement_summary = settlement.finish_with_summary(&Ok::<(), anyhow::Error>(()));
        assert_eq!(settlement_summary.elapsed_ms, 43);
        assert_eq!(settlement_summary.attributed_ms, 40);
        assert_eq!(settlement_summary.counters.candidates, 3);
        assert_eq!(settlement_summary.counters.skipped, 1);
        assert_eq!(settlement_summary.counters.settled, 2);
        assert_eq!(settlement_summary.counters.checkpoints, 2);
        assert_eq!(settlement_summary.counters.queue_entries_changed, 0);
        assert_eq!(settlement_summary.counters.max_item_ms, Some(11));

        clock.advance_ms(4); // unattributed epilogue
        summary = durable.finish_with_summary(&Ok::<(), anyhow::Error>(()));
    });

    // Grandparent attributes only direct children (7 + 43 = 50), no double-counting.
    assert_eq!(summary.elapsed_ms, 59);
    assert_eq!(summary.attributed_ms, 50);
    assert_eq!(summary.counters.checkpoints, 2);
    assert_eq!(summary.counters.queue_entries_changed, 4);
    assert_eq!(summary.counters.settled, 2);
    assert_eq!(summary.counters.skipped, 1);
    assert_eq!(summary.counters.failed, 0);
    assert_eq!(summary.counters.candidates, 3);
    assert_eq!(summary.counters.batches, 6);
    assert_eq!(summary.counters.write_tx_count, 3);
    assert_eq!(summary.counters.max_write_tx_ms, 11);
    assert_eq!(summary.counters.max_item_ms, Some(11));

    // Verify per-stage log lines exist once (aggregated, never per-item) and omit agent_id.
    assert!(!output.contains("agent_id="), "{output}");
    let select_counters = output
        .lines()
        .filter(|line| {
            line.contains("phase=\"startup_checkpoint_select\"")
                && line.contains("state=\"counters\"")
        })
        .collect::<Vec<_>>();
    assert_eq!(select_counters.len(), 1, "{output}");
    assert!(select_counters[0].contains("elapsed_ms=15"), "{output}");
    assert!(select_counters[0].contains("candidates=3"), "{output}");
    assert!(select_counters[0].contains("max_item_ms=8"), "{output}");
    assert!(select_counters[0].contains("skipped=1"), "{output}");

    let finish_counters = output
        .lines()
        .filter(|line| {
            line.contains("phase=\"startup_checkpoint_finish\"")
                && line.contains("state=\"counters\"")
        })
        .collect::<Vec<_>>();
    assert_eq!(finish_counters.len(), 1, "{output}");
    assert!(finish_counters[0].contains("elapsed_ms=15"), "{output}");
    assert!(finish_counters[0].contains("candidates=2"), "{output}");
    assert!(finish_counters[0].contains("max_item_ms=11"), "{output}");
    assert!(finish_counters[0].contains("settled=2"), "{output}");
    assert!(finish_counters[0].contains("checkpoints=2"), "{output}");

    let durable_counters = output
        .lines()
        .find(|line| {
            line.contains("phase=\"durable_reconcile\"") && line.contains("state=\"counters\"")
        })
        .expect("durable_reconcile counters");
    assert!(
        durable_counters.contains("elapsed_ms=59")
            && durable_counters.contains("attributed_ms=50")
            && durable_counters.contains("unattributed_ms=9")
            && durable_counters.contains("checkpoints=2")
            && durable_counters.contains("queue_entries_changed=4"),
        "{durable_counters}"
    );
}

#[test]
fn zero_ms_executed_stage_is_distinct_from_unexecuted_stage() {
    let clock = ManualStartupClock::new();
    let obs = StartupObservation::with_id("startup-zero".to_string()).with_clock(clock);

    let unexecuted_output = capture_logs(|| {
        let scope = obs.scope("startup_checkpoint_settlement");
        let discovery = scope.child_counted("startup_checkpoint_discovery");
        discovery.finish(&Ok::<(), anyhow::Error>(()));
        AggregatedStartupStage::new("startup_checkpoint_select").flush_into(&scope);
        AggregatedStartupStage::new("startup_checkpoint_finish").flush_into(&scope);
        let summary = scope.finish_with_summary(&Ok::<(), anyhow::Error>(()));
        assert_eq!(summary.elapsed_ms, 0);
        assert_eq!(summary.counters.max_item_ms, None);
    });
    assert!(
        unexecuted_output.contains("phase=\"startup_checkpoint_discovery\"")
            && unexecuted_output.contains("elapsed_ms=0"),
        "{unexecuted_output}"
    );
    assert!(
        !unexecuted_output.contains("phase=\"startup_checkpoint_select\""),
        "{unexecuted_output}"
    );
    assert!(
        !unexecuted_output.contains("phase=\"startup_checkpoint_finish\""),
        "{unexecuted_output}"
    );
    assert!(
        !unexecuted_output.contains("max_item_ms="),
        "{unexecuted_output}"
    );

    let zero_ms_output = capture_logs(|| {
        let scope = obs.scope("startup_checkpoint_settlement");
        let mut select_stage = AggregatedStartupStage::new("startup_checkpoint_select");
        select_stage.record_attempt(0, true);
        select_stage.flush_into(&scope);
        let mut finish_stage = AggregatedStartupStage::new("startup_checkpoint_finish");
        finish_stage.record_attempt(0, true);
        finish_stage.counters().add_settled(1);
        finish_stage.counters().add_checkpoints(1);
        finish_stage.flush_into(&scope);
        let summary = scope.finish_with_summary(&Ok::<(), anyhow::Error>(()));
        assert_eq!(summary.elapsed_ms, 0);
        assert_eq!(summary.counters.max_item_ms, Some(0));
        assert_eq!(summary.counters.settled, 1);
        assert_eq!(summary.counters.checkpoints, 1);
    });
    assert!(
        zero_ms_output.contains("phase=\"startup_checkpoint_select\"")
            && zero_ms_output.contains("phase=\"startup_checkpoint_finish\"")
            && zero_ms_output.contains("max_item_ms=0"),
        "{zero_ms_output}"
    );
}

#[test]
fn aggregated_stage_failure_marks_error_without_counting_failed_item_as_settled() {
    let clock = ManualStartupClock::new();
    let obs = StartupObservation::with_id("startup-fail".to_string()).with_clock(clock.clone());
    let mut summary = StartupPhaseSummary::default();
    let output = capture_logs(|| {
        let scope = obs.scope("startup_checkpoint_settlement");
        let mut finish_stage = AggregatedStartupStage::new("startup_checkpoint_finish");
        // Item 1 succeeds in 3ms
        finish_stage.record_attempt(3_000, true);
        finish_stage.counters().add_settled(1);
        finish_stage.counters().add_checkpoints(1);
        // Item 2 fails in 9ms; must not increment settled or checkpoints
        finish_stage.record_attempt(9_000, false);
        clock.advance_ms(12);
        finish_stage.flush_into(&scope);
        let err: Result<()> = Err(anyhow::anyhow!("secret=do-not-log"));
        summary = scope.finish_with_summary(&err);
    });

    assert_eq!(summary.counters.settled, 1);
    assert_eq!(summary.counters.checkpoints, 1);
    assert_eq!(summary.counters.failed, 1);
    assert_eq!(summary.counters.max_item_ms, Some(9));
    assert!(!output.contains("secret=do-not-log"), "{output}");
    let finish_line = output
        .lines()
        .find(|line| {
            line.contains("phase=\"startup_checkpoint_finish\"")
                && line.contains("state=\"finished\"")
        })
        .expect("finish finished line");
    assert!(
        finish_line.contains("outcome=\"error\"")
            && finish_line.contains("error_class=\"startup_checkpoint_finish\"")
            && finish_line.contains("elapsed_ms=12"),
        "{finish_line}"
    );
    let scope_line = output
        .lines()
        .find(|line| {
            line.contains("phase=\"startup_checkpoint_settlement\"")
                && line.contains("state=\"finished\"")
        })
        .expect("scope finished line");
    assert!(scope_line.contains("outcome=\"error\""), "{scope_line}");
}

#[test]
fn dropped_child_scope_reports_incomplete_and_folds_into_parent() {
    let clock = ManualStartupClock::new();
    let obs = StartupObservation::with_id("startup-drop".to_string()).with_clock(clock.clone());
    let mut parent_summary = StartupPhaseSummary::default();
    let output = capture_logs(|| {
        let parent = obs.scope("durable_reconcile");
        {
            let child_scope = parent.child_scope("startup_checkpoint_settlement");
            clock.advance_ms(5);
            child_scope.counters().unwrap().add_failed(1);
        }
        clock.advance_ms(2);
        parent_summary = parent.finish_with_summary(&Ok::<(), anyhow::Error>(()));
    });
    assert_eq!(parent_summary.elapsed_ms, 7);
    assert_eq!(parent_summary.attributed_ms, 5);
    assert_eq!(parent_summary.counters.failed, 1);
    let child_finished = output
        .lines()
        .find(|line| {
            line.contains("phase=\"startup_checkpoint_settlement\"")
                && line.contains("state=\"finished\"")
        })
        .expect("child_scope finished");
    assert!(
        child_finished.contains("outcome=\"incomplete\""),
        "{child_finished}"
    );
}
