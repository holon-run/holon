use super::*;

#[tokio::test]
async fn attributes_context_sql_across_await_without_counting_unrelated_statements() {
    let probe = IoProbe::start();
    let measured_db = Connection::open_in_memory().unwrap();
    let unrelated_db = Connection::open_in_memory().unwrap();
    observe_sql_connection(&measured_db).unwrap();
    observe_sql_connection(&unrelated_db).unwrap();
    let (started, in_scope) = tokio::sync::oneshot::channel();
    let (resume, continue_scope) = tokio::sync::oneshot::channel();
    let measured =
        ContextCaptureMode::Preview.measure(ContextCaptureStage::OwnerAcquisition, async {
            measured_db.execute_batch("SELECT 1").unwrap();
            started.send(()).unwrap();
            continue_scope.await.unwrap();
            measured_db
                .execute_batch("BEGIN; CREATE TABLE measured (id INTEGER); COMMIT")
                .unwrap();
            record_context_owner_reserved(Some(Instant::now()));
            let sample = CONTEXT_CAPTURE.with(Cell::get);
            assert_eq!(sample.sql_read_statements, 1);
            assert_eq!(sample.sql_write_statements, 1);
            assert_eq!(sample.sql_control_statements, 2);
            assert!(sample.owner_reservation_wait_micros.is_some());
        });
    let unrelated = async {
        in_scope.await.unwrap();
        assert!(CONTEXT_CAPTURE.try_with(Cell::get).is_err());
        unrelated_db.execute_batch("SELECT 2").unwrap();
        resume.send(()).unwrap();
    };
    tokio::join!(measured, unrelated);
    ContextCaptureMode::Execution.measure_sync(ContextCaptureStage::DurableCapture, || {
        measured_db.execute_batch("SELECT 3").unwrap();
        assert_eq!(CONTEXT_CAPTURE.with(Cell::get).sql_read_statements, 1);
    });
    assert!(CONTEXT_CAPTURE.try_with(Cell::get).is_err());
    let report = probe.snapshot();
    assert!(report.timing_samples.iter().any(|timing| {
        timing.kind == TimingKind::ContextCaptureStage
            && timing.context_capture.is_some_and(|sample| {
                sample.mode == ContextCaptureMode::Preview
                    && sample.stage == ContextCaptureStage::OwnerAcquisition
                    && sample.sql_read_statements == 1
                    && sample.sql_write_statements == 1
                    && sample.sql_control_statements == 2
            })
    }));
}

#[test]
fn observes_runtime_connection_configuration() {
    let mut probe = IoProbe::start();
    let directory = tempfile::tempdir().unwrap();
    let db = crate::runtime_db::RuntimeDb::open_and_migrate(
        directory.path().join("runtime.sqlite"),
        directory.path().join("runtime.lock"),
    )
    .unwrap();
    probe.reset();
    let _connection = db.connection().unwrap();
    let report = probe.snapshot();
    assert!(report.counters.runtime_db_connection_opens >= 1);
    // No domain query was requested: the connection's configuration itself
    // executes SQL and must be inside the statement observer's coverage.
    assert!(report.counters.sql_read_statements >= 1);
}

#[test]
fn measures_real_statements_content_and_completed_context_without_payloads() {
    let mut probe = IoProbe::start();
    let connection = Connection::open_in_memory().unwrap();
    observe_sql_connection(&connection).unwrap();
    connection.execute_batch("CREATE TABLE measured (value TEXT); BEGIN; INSERT INTO measured VALUES ('private'); COMMIT;").unwrap();
    let value: String = connection
        .query_row("SELECT value FROM measured", [], |r| r.get(0))
        .unwrap();
    assert_eq!(value, "private");
    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(file.path(), "secret body").unwrap();
    assert_eq!(read_to_string(file.path()).unwrap(), "secret body");
    let _guard = context_preparation("probe-fixture");
    context_request_prepared("probe-fixture");
    let report = probe.snapshot();
    assert!(report.counters.sql_read_statements >= 1);
    assert!(report.counters.sql_write_statements >= 2);
    assert!(report.counters.sql_control_statements >= 2);
    assert!(report.counters.file_read_bytes >= 11);
    assert!(report
        .timing_samples
        .iter()
        .any(|s| s.kind == TimingKind::ContextPreparationToRequest));
    let serialized = serde_json::to_string(&report).unwrap();
    assert!(!serialized.contains("secret body"));
    assert!(!serialized.contains("private"));
    probe.reset();
    let _: String = connection
        .query_row("SELECT value FROM measured", [], |r| r.get(0))
        .unwrap();
    assert!(probe.snapshot().counters.sql_read_statements >= 1);
}
