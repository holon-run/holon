use super::*;
use std::{io, sync::Arc};

#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<u8>>>);

impl io::Write for Log {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Log {
    fn capture() -> (Self, tracing::Dispatch) {
        let log = Self::default();
        let writer = log.clone();
        let dispatch = tracing::Dispatch::new(
            tracing_subscriber::fmt()
                .without_time()
                .with_ansi(false)
                .with_writer(move || writer.clone())
                .finish(),
        );
        (log, dispatch)
    }

    fn contents(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
    }
}

#[test]
fn heartbeat_reports_blocked_first_step_with_unknown_counters() {
    let (log, dispatch) = Log::capture();
    let started = Instant::now();
    let progress = V133Progress::new(started);
    tracing::dispatcher::with_default(&dispatch, || {
        progress.reclaim("cold_scan", "agent-hash", 2, None);
        let mut scheduled = [started + Duration::from_secs(30)].into_iter();
        progress.heartbeat_loop(|interval| {
            assert_eq!(interval, Duration::from_secs(30));
            scheduled.next()
        });
    });
    let logs = log.contents();
    let heartbeat = logs
        .lines()
        .find(|line| line.contains("migration heartbeat"))
        .expect("heartbeat must not wait for a row");
    for field in [
        "migration_version=133",
        "phase=\"cold_scan\"",
        "incarnation=2",
        "agent_digest=\"agent-hash\"",
        "duration_ms=30000",
    ] {
        assert!(heartbeat.contains(field), "{field}: {heartbeat}");
    }
    for unknown in [
        "processed_candidates=",
        "reclaimed_rows=",
        "family=",
        "committed=",
    ] {
        assert!(!heartbeat.contains(unknown), "{unknown}: {heartbeat}");
    }
}

#[test]
fn phase_failure_logs_explicit_rollback_and_never_committed() -> Result<()> {
    let (log, dispatch) = Log::capture();
    let mut db = Connection::open_in_memory()?;
    ensure_migration_table(&db)?;
    let migration = MIGRATIONS
        .iter()
        .find(|m| m.version == SHADOW_QUALIFICATION_RETIREMENT_VERSION)
        .unwrap();
    tracing::dispatcher::with_default(&dispatch, || {
        let error = apply_migration(&mut db, migration, |tx, step| {
                let RuntimeBackfill::RetireShadowQualificationTables(progress) = step else {
                    unreachable!();
                };
                progress.object("cold_check_index", "input_native_known_birth");
                tx.execute_batch(
                    "CREATE TABLE synthetic_probe(private_fixture_token CHECK(private_fixture_token > 0));
                     INSERT INTO synthetic_probe VALUES(-1);",
                )?;
                Ok(())
            })
            .unwrap_err();
        assert!(format!("{error:#}").contains("private_fixture_token"));
    });
    let logs = log.contents();
    let failure = logs
        .lines()
        .find(|line| line.contains("v133 migration failed"))
        .expect("v133 rollback event");
    for field in [
        "rollback=\"confirmed\"",
        "phase=\"cold_check_index\"",
        "object=\"input_native_known_birth\"",
        "sqlite_extended_code=275",
        "retry from the last committed version",
    ] {
        assert!(failure.contains(field), "{field}: {failure}");
    }
    assert!(!logs.contains("private_fixture_token"), "{logs}");
    assert!(!logs.contains("committed=true"), "{logs}");
    Ok(())
}

#[test]
fn index_failure_logs_distinct_safe_reason_codes() {
    use V133IndexValidationError::{WrongIndexKey, WrongIndexTarget};

    for (error, code) in [
        (WrongIndexTarget, "wrong_index_target"),
        (WrongIndexKey, "wrong_index_key"),
    ] {
        let (log, dispatch) = Log::capture();
        tracing::dispatcher::with_default(&dispatch, || {
            let progress = V133Progress::new(Instant::now());
            progress.object("cold_check_index", "input_native_known_birth");
            progress.fail(
                "confirmed",
                &anyhow::Error::new(error).context("private_context"),
            );
        });
        let logs = log.contents();
        assert!(logs.contains(&format!("reason_code=\"{code}\"")), "{logs}");
        assert!(!logs.contains("private_context"), "{logs}");
        assert!(!logs.contains("sqlite_extended_code"), "{logs}");
    }
}
