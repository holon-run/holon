use super::*;
use std::collections::BTreeMap;
use std::sync::atomic::AtomicU64;
use std::sync::mpsc::{Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use tracing::field::{Field, Visit};
use tracing_subscriber::prelude::*;

type Fields = BTreeMap<String, String>;
const WATCHDOG: Duration = Duration::from_secs(5);

// A scoped subscriber routes events locally, but callsite interest is cached
// process-wide. Other migration tests hit the same callsites without capture.
pub(in super::super) fn run_tracing_test_in_child() -> Result<bool> {
    const CHILD_TEST: &str = "HOLON_V130_TRACING_CHILD_TEST";
    let thread = thread::current();
    let test_name = thread.name().expect("named libtest thread");
    if std::env::var(CHILD_TEST).as_deref() == Ok(test_name) {
        return Ok(false);
    }

    let output = std::process::Command::new(std::env::current_exe()?)
        .args([test_name, "--exact", "--nocapture", "--test-threads=1"])
        .env(CHILD_TEST, test_name)
        .output()?;
    anyhow::ensure!(
        output.status.success(),
        "isolated {test_name} failed:\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    Ok(true)
}

#[derive(Clone)]
struct Capture {
    events: Arc<Mutex<Vec<Fields>>>,
    heartbeat: Sender<u64>,
}

pub(in super::super) fn capture_phase_finishes(
    run: impl FnOnce() -> Result<()>,
) -> Result<Vec<(String, [usize; 3])>> {
    let (observed, _heartbeat) = mpsc::channel();
    let capture = Capture {
        events: Arc::default(),
        heartbeat: observed,
    };
    tracing::subscriber::with_default(tracing_subscriber::registry().with(capture.clone()), run)?;
    let events = capture.events.lock().unwrap();
    Ok(events
        .iter()
        .filter(|f| f.get("event").is_some_and(|kind| kind == "finished"))
        .map(|f| {
            (
                f["phase"].clone(),
                ["processed_scopes", "processed_rows", "validated_rows"]
                    .map(|key| f[key].parse().unwrap()),
            )
        })
        .collect())
}

struct Visitor<'a>(&'a mut Fields);

impl Visit for Visitor<'_> {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.0.insert(field.name().to_owned(), format!("{value:?}"));
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        self.0.insert(field.name().to_owned(), value.to_owned());
    }
}

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Capture {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        if event.metadata().target() != TARGET {
            return;
        }
        let mut fields = Fields::new();
        event.record(&mut Visitor(&mut fields));
        let heartbeat =
            (fields.get("event").is_some_and(|kind| kind == "heartbeat")).then(|| ms(&fields));
        self.events.lock().unwrap().push(fields);
        if let Some(duration) = heartbeat {
            self.heartbeat.send(duration).unwrap();
        }
    }
}

fn ms(fields: &Fields) -> u64 {
    fields["elapsed_ms"].parse().unwrap()
}

#[derive(Default)]
struct TestClock(AtomicU64);

impl TestClock {
    fn advance_to(&self, secs: u64) {
        self.0.store(secs, Ordering::SeqCst);
    }

    fn elapsed(&self) -> Duration {
        Duration::from_secs(self.0.load(Ordering::SeqCst))
    }

    fn wait(&self, tick: &Receiver<u64>, stop: &Receiver<()>, delay: Duration) -> bool {
        assert!(delay <= Duration::from_secs(30));
        loop {
            if stop.try_recv() != Err(TryRecvError::Empty) {
                return false;
            }
            match tick.recv_timeout(Duration::from_millis(1)) {
                Ok(secs) => {
                    self.advance_to(secs);
                    return true;
                }
                Err(RecvTimeoutError::Disconnected) => return false,
                Err(RecvTimeoutError::Timeout) => continue,
            }
        }
    }
}

fn report_heartbeat(tick: &Sender<u64>, heartbeat: &Receiver<u64>, secs: u64) {
    tick.send(secs).unwrap();
    assert_eq!(heartbeat.recv_timeout(WATCHDOG).unwrap(), secs * 1000);
}

fn assert_cadence(events: &[Fields], expected_phase: &str) {
    assert_eq!(events.first().unwrap()["event"], "started");
    assert_eq!(ms(&events[0]), 0);
    assert_eq!(events.last().unwrap()["event"], "finished");
    assert_eq!(ms(events.last().unwrap()), 95_000);
    assert!(events.iter().all(|fields| {
        fields["migration_version"] == "130"
            && fields["phase"] == expected_phase
            && fields["committed"] == "false"
    }));
    assert!(events.iter().filter(|f| f["event"] == "heartbeat").count() >= 3);
    assert!(events.windows(2).all(|pair| {
        let (previous, next) = (ms(&pair[0]), ms(&pair[1]));
        next >= previous && next - previous <= 30_000
    }));
}

#[test]
fn v130_each_phase_reports_completed_work_and_zero_delta_heartbeats() -> Result<()> {
    if run_tracing_test_in_child()? {
        return Ok(());
    }
    let (observed, heartbeat) = mpsc::channel();
    let capture = Capture {
        events: Arc::default(),
        heartbeat: observed,
    };
    tracing::subscriber::with_default(tracing_subscriber::registry().with(capture.clone()), || {
        for (phase, name) in [
            (Phase::Tombstone, "tombstone_backfill"),
            (Phase::Scope, "scope_backfill"),
            (Phase::RecoveryOutcome, "recovery_outcome_backfill"),
        ] {
            let clock = &TestClock::default();
            let (ticks, tick) = mpsc::channel();
            phase.run_with_clock(
                || clock.elapsed(),
                move |stop, delay| clock.wait(&tick, stop, delay),
                |progress| {
                    report_heartbeat(&ticks, &heartbeat, 25);
                    progress.row_processed();
                    if matches!(phase, Phase::Scope) {
                        progress.row_validated();
                        progress.scope_processed();
                    }
                    report_heartbeat(&ticks, &heartbeat, 50);
                    report_heartbeat(&ticks, &heartbeat, 75);
                    clock.advance_to(95);
                    progress.row_processed();
                    Ok(())
                },
            )?;
            let events = std::mem::take(&mut *capture.events.lock().unwrap());
            assert_cadence(&events, name);
            assert_eq!(events[1]["processed_rows"], "0");
            let scoped = if matches!(phase, Phase::Scope) {
                "1"
            } else {
                "0"
            };
            for fields in &events[2..4] {
                assert_eq!(fields["processed_rows"], "1");
                assert_eq!(fields["processed_scopes"], scoped);
                assert_eq!(fields["validated_rows"], scoped);
            }
            assert_eq!(events[4]["processed_rows"], "2");
        }
        Ok(())
    })
}

#[test]
fn v130_heartbeats_while_the_entire_backfill_call_is_blocked_without_callbacks() -> Result<()> {
    if run_tracing_test_in_child()? {
        return Ok(());
    }
    let (observed, heartbeat) = mpsc::channel();
    let capture = Capture {
        events: Arc::default(),
        heartbeat: observed,
    };
    let clock = &TestClock::default();
    let (ticks, tick) = mpsc::channel();
    let (entered, blocked) = mpsc::channel();
    let (release, released) = mpsc::channel();
    tracing::subscriber::with_default(
        tracing_subscriber::registry().with(capture.clone()),
        || {
            thread::scope(|scope| {
                scope.spawn(move || {
                    blocked.recv_timeout(WATCHDOG).unwrap();
                    for secs in [25, 50, 75] {
                        report_heartbeat(&ticks, &heartbeat, secs);
                    }
                    clock.advance_to(95);
                    release.send(()).unwrap();
                });
                Phase::RecoveryOutcome.run_with_clock(
                    || clock.elapsed(),
                    move |stop, delay| clock.wait(&tick, stop, delay),
                    |_| {
                        entered.send(()).unwrap();
                        // Stand-in for a single call to sqlite3_step that does
                        // not return rows or invoke a SQLite/user callback.
                        released.recv_timeout(WATCHDOG)?;
                        Ok(())
                    },
                )
            })
        },
    )?;
    let events = capture.events.lock().unwrap();
    assert_cadence(&events, "recovery_outcome_backfill");
    for fields in events.iter() {
        assert_eq!(fields["processed_rows"], "0");
        assert_eq!(fields["processed_scopes"], "0");
        assert_eq!(fields["validated_rows"], "0");
    }
    Ok(())
}
