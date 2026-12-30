use super::*;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

mod publication_tests;

fn open_derived_db(temp: &tempfile::TempDir) -> Result<RuntimeDb> {
    RuntimeDb::open_and_migrate(
        temp.path().join("runtime.sqlite"),
        temp.path().join("runtime.lock"),
    )
}

fn write_admissions(db: &RuntimeDb) -> u64 {
    db.reader_pool_writer_weak_for_tests()
        .upgrade()
        .expect("writer state alive")
        .write_channel_admissions_for_tests()
        .expect("write queue healthy")
}

fn derived_context(agent_id: &str) -> crate::runtime_db::write_queue::RuntimeDbWriteContext {
    crate::runtime_db::write_queue::RuntimeDbWriteContext::sync(
        "runtime_db.bootstrap_derived",
        "unknown",
    )
    .with_agent_id(agent_id)
}

fn external_connection(temp: &tempfile::TempDir) -> Result<rusqlite::Connection> {
    let connection = rusqlite::Connection::open(temp.path().join("runtime.sqlite"))?;
    connection.busy_timeout(Duration::from_secs(10))?;
    Ok(connection)
}

fn read_identity_count(tx: &rusqlite::Transaction<'_>) -> Result<i64> {
    Ok(
        tx.query_row("SELECT count(*) FROM agent_identities", [], |row| {
            row.get(0)
        })?,
    )
}

fn projection_conflict(agent_id: &str, incarnation: u64) -> anyhow::Error {
    use crate::runtime_db::input_evidence_snapshot::{
        ConstructorQuarantineSource, ScopedConstructorFailure,
    };
    anyhow!("fixture conflict").context(ScopedConstructorFailure {
        agent_id: agent_id.into(),
        incarnation,
        kind: ConstructorQuarantineSource::WorkProjectionConflict,
    })
}

#[test]
fn constructor_proof_is_bound_to_the_actual_query_or_rolled_back_callback() -> Result<()> {
    let home = tempfile::tempdir()?;
    let db = open_derived_db(&home)?;
    db.transaction(|tx| {
        tx.execute_batch("CREATE TABLE constructor_proof_probe (value INTEGER)")?;
        Ok(())
    })?;
    for writes in [false, true] {
        let before = write_admissions(&db);
        let error =
            load_derived_bootstrap_domains(&db, "agent", 2, derived_context("agent"), |tx| {
                if writes {
                    tx.execute("INSERT INTO constructor_proof_probe VALUES (1)", [])?;
                }
                Err::<(), _>(projection_conflict("agent", 2))
            })
            .unwrap_err();
        let claim = AgentRecoveryConstructorQuarantine::from_error(&error)
            .expect("exact callback evidence with no durable write");
        assert_eq!(claim.agent_id, "agent");
        assert_eq!(claim.incarnation, 2);
        assert_eq!(write_admissions(&db) - before, u64::from(writes));
        let rows: u64 = db.connection()?.query_row(
            "SELECT count(*) FROM constructor_proof_probe",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(rows, 0);
    }
    Ok(())
}

#[test]
fn query_only_missing_strict_reference_proves_non_commit_without_writer_admission() -> Result<()> {
    use crate::runtime_db::input_evidence_snapshot::{
        ConstructorQuarantineSource, InputEvidenceSnapshotError,
    };
    use crate::runtime_db::{persistence_certainty, PersistenceCertainty};

    let home = tempfile::tempdir()?;
    let db = open_derived_db(&home)?;
    let before = write_admissions(&db);
    for incarnation in [1, 2] {
        let error =
            load_derived_bootstrap_domains(&db, "agent", 2, derived_context("agent"), |_| {
                Err::<(), _>(
                    InputEvidenceSnapshotError::StrictReferenceMissingWithoutTombstone {
                        agent_id: "agent".into(),
                        incarnation,
                        evidence_id: "message:missing".into(),
                    }
                    .into(),
                )
            })
            .unwrap_err();
        let claim = AgentRecoveryConstructorQuarantine::from_error(&error);
        if incarnation == 2 {
            assert_eq!(
                claim.unwrap().kind,
                ConstructorQuarantineSource::StrictInputEvidenceReferenceMissing
            );
            assert_eq!(
                persistence_certainty(&error),
                Some(PersistenceCertainty::DefinitelyNotCommitted)
            );
        } else {
            assert!(claim.is_none());
            assert_eq!(persistence_certainty(&error), None);
        }
    }
    assert_eq!(write_admissions(&db), before);
    Ok(())
}

#[test]
fn query_only_constructor_proof_must_survive_reader_cleanup() {
    use crate::runtime_db::input_evidence_snapshot::{
        ConstructorQuarantineSource, ScopedConstructorFailure,
    };
    use crate::runtime_db::{RuntimeDbProtectionError, RuntimeDbRetryableError};

    let captured = derived_constructor_evidence(&projection_conflict("agent", 2), "agent", 2);
    assert_eq!(
        captured,
        Some(ConstructorQuarantineSource::WorkProjectionConflict)
    );

    let path = std::path::Path::new("runtime.sqlite");
    for error in [
        RuntimeDbProtectionError::new(path, "fixture protection failure").into(),
        RuntimeDbRetryableError::new("reader check scope", path, "fixture cancellation").into(),
        projection_conflict("foreign", 2),
        projection_conflict("agent", 1),
        anyhow::Error::new(ScopedConstructorFailure {
            agent_id: "agent".into(),
            incarnation: 2,
            kind: ConstructorQuarantineSource::TaskProjectionConflict,
        }),
    ] {
        let original = format!("{error:#}");
        let returned = certify_derived_constructor_failure(
            error,
            "agent",
            2,
            DerivedAttempt::QueryOnly,
            captured,
        );
        assert!(
            AgentRecoveryConstructorQuarantine::from_error(&returned).is_none(),
            "reader returned a different error: {original}"
        );
        assert_eq!(format!("{returned:#}"), original);
    }
}

#[test]
fn constructor_proof_cannot_override_foreign_scope_uncertainty_or_infrastructure() {
    use crate::runtime_db::input_evidence_snapshot::{
        ConstructorQuarantineSource, ScopedConstructorFailure,
    };
    use crate::runtime_db::persistence::{
        mark_persistence_failure, PersistenceCertainty, PersistenceFailurePhase,
    };
    use rusqlite::ffi;
    let evidence = |error| derived_constructor_evidence(&error, "agent", 2);
    assert!(evidence(projection_conflict("agent", 1)).is_none());
    assert!(evidence(projection_conflict("foreign", 2)).is_none());
    let proof = evidence(projection_conflict("agent", 2));
    assert!(proof.is_some());
    for evidence in [None, proof] {
        let error = certify_derived_constructor_failure(
            projection_conflict("agent", 2),
            "agent",
            2,
            DerivedAttempt::DeferredWriter,
            evidence,
        );
        assert!(AgentRecoveryConstructorQuarantine::from_error(&error).is_none());
    }
    let uncertain = mark_persistence_failure(
        projection_conflict("agent", 2),
        PersistenceCertainty::Indeterminate,
        PersistenceFailurePhase::Rollback,
        Some("rollback error".into()),
    );
    assert!(evidence(uncertain).is_none());
    for code in [
        ffi::SQLITE_CORRUPT,
        ffi::SQLITE_IOERR_READ,
        ffi::SQLITE_FULL,
        ffi::SQLITE_BUSY_SNAPSHOT,
        ffi::SQLITE_LOCKED_SHAREDCACHE,
    ] {
        let error = anyhow::Error::new(rusqlite::Error::SqliteFailure(ffi::Error::new(code), None))
            .context("nested storage failure")
            .context(ScopedConstructorFailure {
                agent_id: "agent".into(),
                incarnation: 2,
                kind: ConstructorQuarantineSource::WorkProjectionConflict,
            });
        assert!(
            evidence(error).is_none(),
            "must not isolate on SQLite code {code}"
        );
    }
}

/// A read-only derived snapshot must run entirely on the reserved
/// preparation reader: zero write-channel turns (#4685 §4.2-2).
#[test]
fn steady_state_derived_snapshot_takes_no_write_channel_turn() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let db = open_derived_db(&temp)?;
    let before = write_admissions(&db);
    let body = |tx: &rusqlite::Transaction<'_>| -> Result<()> {
        read_identity_count(tx)?;
        Ok(())
    };
    load_derived_bootstrap_domains(
        &db,
        "steady-agent",
        1,
        derived_context("steady-agent"),
        &body,
    )?;
    assert_eq!(write_admissions(&db), before);
    Ok(())
}

/// A slow read body must not hold the SQLite write lock: an external
/// BEGIN IMMEDIATE probe keeps acquiring the lock throughout (#4685
/// §4.2-1, continuous hold budget 500ms; the read body deliberately
/// runs longer than the budget).
#[test]
fn slow_derived_read_body_holds_no_continuous_write_lock() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let db = open_derived_db(&temp)?;
    let mut probe = external_connection(&temp)?;
    let max_block_ms = Arc::new(AtomicU64::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    let probe_thread = {
        let max_block_ms = Arc::clone(&max_block_ms);
        let stop = Arc::clone(&stop);
        std::thread::spawn(move || {
            while !stop.load(Ordering::SeqCst) {
                let started = Instant::now();
                // A failed probe still reports how long the write lock
                // was unavailable to an external writer.
                let _ = (|| -> Result<()> {
                    let transaction = probe
                        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
                    transaction.commit()?;
                    Ok(())
                })();
                max_block_ms.fetch_max(started.elapsed().as_millis() as u64, Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(10));
            }
        })
    };
    let body_started = Instant::now();
    let body = |tx: &rusqlite::Transaction<'_>| -> Result<()> {
        let deadline = Instant::now() + Duration::from_millis(600);
        while Instant::now() < deadline {
            read_identity_count(tx)?;
            std::thread::sleep(Duration::from_millis(5));
        }
        Ok(())
    };
    load_derived_bootstrap_domains(&db, "probe-agent", 1, derived_context("probe-agent"), &body)?;
    let body_elapsed = body_started.elapsed();
    stop.store(true, Ordering::SeqCst);
    probe_thread.join().expect("probe thread must join");
    assert!(
        body_elapsed >= Duration::from_millis(600),
        "fixture read body must outlast the write-lock budget"
    );
    let blocked = max_block_ms.load(Ordering::SeqCst);
    assert!(
        blocked < 500,
        "continuous write-lock hold {blocked}ms exceeded the 500ms budget"
    );
    Ok(())
}

/// A concurrent writer committing between the deferred snapshot and the
/// first write makes the upgrade fail with SQLITE_BUSY_SNAPSHOT; the
/// rejection stays rolled back, and only one bounded retry runs: two
/// reader attempts (write rejected) plus two writer attempts (#4685
/// §4.2-3).
#[test]
fn derived_busy_snapshot_rejection_is_bounded_to_one_retry() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let db = open_derived_db(&temp)?;
    let external = external_connection(&temp)?;
    external.execute("CREATE TABLE busy_probe(marker INTEGER)", [])?;
    let admissions_before = write_admissions(&db);
    let external_writes = AtomicUsize::new(0);
    let body = |tx: &rusqlite::Transaction<'_>| -> Result<()> {
        read_identity_count(tx)?;
        external.execute("INSERT INTO busy_probe(marker) VALUES (1)", [])?;
        external_writes.fetch_add(1, Ordering::SeqCst);
        tx.execute("INSERT INTO busy_probe(marker) VALUES (2)", [])?;
        Ok(())
    };
    let error =
        load_derived_bootstrap_domains(&db, "busy-agent", 1, derived_context("busy-agent"), &body)
            .expect_err("an exhausted bounded retry must surface the rejection");
    assert_eq!(
        crate::runtime_db::persistence_certainty(&error),
        Some(crate::runtime_db::PersistenceCertainty::DefinitelyNotCommitted),
        "the busy-snapshot rejection must be definitely-not-committed"
    );
    assert!(
        is_sqlite_busy_snapshot(&error),
        "the surfaced rejection must keep the SQLITE_BUSY_SNAPSHOT cause"
    );
    assert_eq!(
        external_writes.load(Ordering::SeqCst),
        4,
        "expected exactly two reader attempts and two writer attempts"
    );
    assert_eq!(
        write_admissions(&db) - admissions_before,
        2,
        "only the two writer-channel deferred attempts take write turns"
    );
    let rows: i64 = external.query_row("SELECT count(*) FROM busy_probe", [], |row| row.get(0))?;
    assert_eq!(
        rows, 4,
        "every upgraded write rolled back; only external rows persist"
    );
    Ok(())
}

/// The single bounded retry recovers once the concurrent writer goes
/// quiet: the second deferred writer attempt upgrades, writes, and
/// commits.
#[test]
fn derived_busy_snapshot_retry_recovers_when_the_writer_goes_quiet() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let db = open_derived_db(&temp)?;
    let external = external_connection(&temp)?;
    external.execute("CREATE TABLE busy_probe(marker INTEGER)", [])?;
    let external_writes = AtomicUsize::new(0);
    let body = |tx: &rusqlite::Transaction<'_>| -> Result<()> {
        read_identity_count(tx)?;
        if external_writes.fetch_add(1, Ordering::SeqCst) < 3 {
            external.execute("INSERT INTO busy_probe(marker) VALUES (1)", [])?;
        }
        tx.execute("INSERT INTO busy_probe(marker) VALUES (2)", [])?;
        Ok(())
    };
    load_derived_bootstrap_domains(
        &db,
        "recover-agent",
        1,
        derived_context("recover-agent"),
        &body,
    )?;
    let rows: i64 = external.query_row("SELECT count(*) FROM busy_probe", [], |row| row.get(0))?;
    assert_eq!(
        rows, 4,
        "three external writes plus one committed in-transaction write"
    );
    Ok(())
}

/// When another writer actively holds the SQLite write lock during the
/// DEFERRED read-to-write upgrade, SQLite returns plain `SQLITE_BUSY` (5)
/// without invoking its busy handler. Falling back once to the immediate
/// writer path waits out the competing writer and completes bootstrap
/// instead of leaving the agent parked in `needs_reconcile` (#5165).
#[test]
fn derived_sqlite_busy_upgrade_falls_back_to_immediate_and_recovers() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let db = open_derived_db(&temp)?;
    let external = external_connection(&temp)?;
    external.execute("CREATE TABLE busy_probe(marker INTEGER)", [])?;
    let admissions_before = write_admissions(&db);
    let attempts = AtomicUsize::new(0);
    let (lock_req_tx, lock_req_rx) = std::sync::mpsc::channel::<()>();
    let (lock_held_tx, lock_held_rx) = std::sync::mpsc::channel::<()>();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let holder = std::thread::spawn(move || -> Result<()> {
        let _ = lock_req_rx.recv();
        let tx = external
            .unchecked_transaction()
            .map_err(anyhow::Error::from)?;
        tx.execute("INSERT INTO busy_probe(marker) VALUES (1)", [])?;
        let _ = lock_held_tx.send(());
        let _ = release_rx.recv();
        std::thread::sleep(Duration::from_millis(80));
        tx.commit()?;
        Ok(())
    });
    let body = |tx: &rusqlite::Transaction<'_>| -> Result<()> {
        read_identity_count(tx)?;
        let attempt = attempts.fetch_add(1, Ordering::SeqCst);
        if attempt == 1 {
            // Attempt 0 is query-only reader (rejected); attempt 1 is the
            // DEFERRED writer upgrade. Hold an active external write lock
            // so SQLite returns plain SQLITE_BUSY (5) without invoking its
            // busy handler, then release shortly after so the immediate
            // fallback can wait and commit.
            lock_req_tx.send(()).expect("signal external holder");
            lock_held_rx.recv().expect("wait for external write lock");
            release_tx.send(()).expect("schedule external release");
        }
        tx.execute("INSERT INTO busy_probe(marker) VALUES (2)", [])?;
        Ok(())
    };
    load_derived_bootstrap_domains(
        &db,
        "busy-immediate-agent",
        1,
        derived_context("busy-immediate-agent"),
        &body,
    )?;
    holder.join().expect("holder thread must join")?;
    assert_eq!(
        attempts.load(Ordering::SeqCst),
        3,
        "expected query-only reader, deferred SQLITE_BUSY attempt, and immediate fallback"
    );
    assert_eq!(
        write_admissions(&db) - admissions_before,
        2,
        "expected one deferred attempt plus one immediate fallback write turn"
    );
    let verify = external_connection(&temp)?;
    let rows: i64 = verify.query_row("SELECT count(*) FROM busy_probe", [], |row| row.get(0))?;
    assert_eq!(rows, 2, "external row plus immediate-fallback row");
    Ok(())
}
