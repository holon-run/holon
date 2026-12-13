//! v133 progress is observational: the worker never touches the database.
use super::*;
use anyhow::Context;
use std::{
    sync::{mpsc, Mutex},
    thread,
    time::Duration,
};

const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(30);

/// Cold index failures reported by the runtime reclaim callback.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum V133IndexValidationError {
    #[error("existing object is not an index on the expected table")]
    WrongIndexTarget,
    #[error("existing index does not match the expected key")]
    WrongIndexKey,
    #[error("missing expected columns in index target")]
    MissingTargetColumns,
    #[error("index target columns do not use BINARY collation")]
    WrongTargetCollation,
}

impl V133IndexValidationError {
    fn reason_code(self) -> &'static str {
        match self {
            Self::WrongIndexTarget => "wrong_index_target",
            Self::WrongIndexKey => "wrong_index_key",
            Self::MissingTargetColumns => "missing_target_columns",
            Self::WrongTargetCollation => "wrong_target_collation",
        }
    }
}

#[derive(Clone, Debug)]
struct Stage {
    phase: &'static str,
    object: Option<&'static str>,
    agent_digest: Option<String>,
    incarnation: Option<i64>,
    family: Option<&'static str>,
    processed: Option<u64>,
    reclaimed: Option<u64>,
}

impl Stage {
    fn new(phase: &'static str) -> Self {
        Self {
            phase,
            object: None,
            agent_digest: None,
            incarnation: None,
            family: None,
            processed: None,
            reclaimed: None,
        }
    }

    fn log(&self, event: &'static str, elapsed: Duration) {
        tracing::info!(
            migration_version = SHADOW_QUALIFICATION_RETIREMENT_VERSION,
            migration_name = RETIRE_SHADOW_QUALIFICATION_TABLES_NAME,
            phase = self.phase,
            object = self.object,
            agent_digest = self.agent_digest.as_deref(),
            incarnation = self.incarnation,
            family = self.family,
            duration_ms = elapsed.as_millis(),
            processed_candidates = self.processed,
            reclaimed_rows = self.reclaimed,
            "{}",
            event
        );
    }
}

/// v133 phase and counters shared with its read-only heartbeat worker.
#[derive(Debug)]
pub struct V133Progress {
    started: Instant,
    stage: Mutex<Stage>,
}

impl V133Progress {
    fn new(started: Instant) -> Self {
        Self {
            started,
            stage: Mutex::new(Stage::new("begin")),
        }
    }

    fn enter(&self, stage: Stage) {
        *self.stage.lock().unwrap() = stage.clone();
        stage.log("starting v133 phase", self.started.elapsed());
    }

    pub fn phase(&self, phase: &'static str) {
        self.enter(Stage::new(phase));
    }

    pub fn object(&self, phase: &'static str, object: &'static str) {
        self.enter(Stage {
            object: Some(object),
            ..Stage::new(phase)
        });
    }

    pub fn reclaim(
        &self,
        phase: &'static str,
        agent_digest: &str,
        incarnation: i64,
        family: Option<&'static str>,
    ) {
        self.enter(Stage {
            agent_digest: Some(agent_digest.to_owned()),
            incarnation: Some(incarnation),
            family,
            ..Stage::new(phase)
        });
    }

    pub fn counts(&self, processed: u64, reclaimed: u64, finished: bool) {
        let completion = {
            let mut stage = self.stage.lock().unwrap();
            stage.processed = Some(processed);
            stage.reclaimed = Some(reclaimed);
            finished.then(|| stage.clone())
        };
        if let Some(stage) = completion {
            stage.log("finished v133 phase", self.started.elapsed());
        }
    }

    fn heartbeat_loop(&self, mut tick: impl FnMut(Duration) -> Option<Instant>) {
        while let Some(now) = tick(HEARTBEAT_INTERVAL) {
            let stage = self.stage.lock().unwrap().clone();
            stage.log("v133 migration heartbeat", now.duration_since(self.started));
        }
    }

    fn fail(&self, rollback: &'static str, error: &anyhow::Error) {
        let stage = self.stage.lock().unwrap().clone();
        let reason_code = error
            .downcast_ref::<V133IndexValidationError>()
            .map(|error| error.reason_code());
        // SQLite messages can include SQL or record content; only log its numeric code.
        let sqlite_extended_code = error.chain().find_map(|cause| {
            cause
                .downcast_ref::<rusqlite::ffi::Error>()
                .map(|error| error.extended_code)
        });
        tracing::error!(
            migration_version = SHADOW_QUALIFICATION_RETIREMENT_VERSION,
            migration_name = RETIRE_SHADOW_QUALIFICATION_TABLES_NAME,
            phase = stage.phase,
            object = stage.object,
            agent_digest = stage.agent_digest.as_deref(),
            incarnation = stage.incarnation,
            family = stage.family,
            duration_ms = self.started.elapsed().as_millis(),
            processed_candidates = stage.processed,
            reclaimed_rows = stage.reclaimed,
            reason_code,
            sqlite_extended_code,
            rollback,
            "v133 migration failed; check the migration ledger and retry from the last committed version"
        );
    }
}

pub(super) fn apply(
    connection: &mut Connection,
    migration: &Migration,
    runtime_backfill: impl FnOnce(&Transaction<'_>, RuntimeBackfill<'_>) -> Result<()>,
    started: Instant,
) -> Result<()> {
    let progress = V133Progress::new(started);
    let result = thread::scope(|scope| {
        let (stop, waiter) = mpsc::channel::<()>();
        let dispatch = tracing::dispatcher::get_default(Clone::clone);
        let progress = &progress;
        if let Err(error) = thread::Builder::new()
            .name("v133-heartbeat".into())
            .spawn_scoped(scope, move || {
                tracing::dispatcher::with_default(&dispatch, || {
                    // This is independent of SQLite: even a blocked first step,
                    // index build, DROP or commit leaves the heartbeat responsive.
                    progress.heartbeat_loop(|interval| match waiter.recv_timeout(interval) {
                        Err(mpsc::RecvTimeoutError::Timeout) => Some(Instant::now()),
                        _ => None,
                    });
                });
            })
        {
            tracing::warn!(%error, "could not start v133 migration heartbeat");
        }
        let result = apply_transaction(connection, migration, runtime_backfill, progress);
        // Disconnect also on unwinding; the scoped thread never outlives the migration.
        drop(stop);
        result
    });
    match result {
        Ok(()) => {
            tracing::info!(
                migration_version = migration.version,
                migration_name = migration.name,
                phase = "commit",
                duration_ms = started.elapsed().as_millis(),
                committed = true,
                "finished runtime database migration"
            );
            Ok(())
        }
        Err((error, rollback)) => {
            progress.fail(rollback, &error);
            Err(error)
        }
    }
}

fn apply_transaction(
    connection: &mut Connection,
    migration: &Migration,
    runtime_backfill: impl FnOnce(&Transaction<'_>, RuntimeBackfill<'_>) -> Result<()>,
    progress: &V133Progress,
) -> std::result::Result<(), (anyhow::Error, &'static str)> {
    let transaction = begin_migration_transaction(connection)
        .map_err(|error| (error.context("v133 begin"), "not_started"))?;
    let work = (|| {
        transaction
            .execute_batch(migration.sql)
            .context("v133 prepare")?;
        progress.phase("reclaim");
        runtime_backfill(
            &transaction,
            RuntimeBackfill::RetireShadowQualificationTables(progress),
        )
        .context("v133 reclaim")?;
        for view in RETIRED_SHADOW_QUALIFICATION_VIEWS {
            progress.object("drop_view", view);
            transaction
                .execute(&format!("DROP VIEW IF EXISTS {view}"), [])
                .with_context(|| format!("v133 drop view {view}"))?;
        }
        for table in RETIRED_SHADOW_QUALIFICATION_TABLES {
            progress.object("drop_table", table);
            transaction
                .execute(&format!("DROP TABLE IF EXISTS {table}"), [])
                .with_context(|| format!("v133 drop table {table}"))?;
        }
        progress.phase("register");
        record_migration(&transaction, migration).context("v133 register")?;
        Ok::<_, anyhow::Error>(())
    })();

    if let Err(error) = work {
        let rollback = if transaction.rollback().is_ok() {
            "confirmed"
        } else {
            "unknown"
        };
        return Err((error, rollback));
    }
    progress.phase("commit");
    // On a commit error, do not claim a rollback we did not independently verify.
    transaction
        .commit()
        .context("v133 commit")
        .map_err(|error| (error, "unknown"))
}

#[cfg(test)]
mod tests {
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
}
