//! Opt-in, process-wide measurement for isolated runtime workloads.
//!
//! Start before constructing the workload's RuntimeDb so all of its connections
//! have the SQLite statement observer. Counters describe executed statements and
//! instrumented content-reader operations, not OS syscalls or physical disk I/O.
//! SQL text, file paths, parameters, and credentials are never retained.

use std::{
    cell::Cell,
    collections::BTreeMap,
    ffi::{c_int, c_void, CStr},
    fs::File,
    future::Future,
    io::{self, Read},
    path::Path,
    sync::{
        atomic::{AtomicU64, AtomicUsize, Ordering},
        Mutex,
    },
    time::{Duration, Instant},
};

use rusqlite::{ffi, Connection};
use serde::{Deserialize, Serialize};

static ACTIVE: AtomicUsize = AtomicUsize::new(0);
static DB_OPENS: AtomicU64 = AtomicU64::new(0);
static SQL_READS: AtomicU64 = AtomicU64::new(0);
static SQL_WRITES: AtomicU64 = AtomicU64::new(0);
static SQL_CONTROL: AtomicU64 = AtomicU64::new(0);
static FILE_OPENS: AtomicU64 = AtomicU64::new(0);
static DIRECTORY_READS: AtomicU64 = AtomicU64::new(0);
static FILE_READS: AtomicU64 = AtomicU64::new(0);
static FILE_BYTES: AtomicU64 = AtomicU64::new(0);
static FILE_ERRORS: AtomicU64 = AtomicU64::new(0);
static TIMINGS_DROPPED: AtomicU64 = AtomicU64::new(0);
static TIMINGS: Mutex<Vec<TimingSample>> = Mutex::new(Vec::new());

#[cfg(any(test, feature = "http-test-support"))]
thread_local! {
    static DENY_RESOURCE_READS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static DENIED_READ_ATTEMPTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}
#[cfg(any(test, feature = "http-test-support"))]
pub struct DenyResourceReaders(bool);
#[cfg(any(test, feature = "http-test-support"))]
impl DenyResourceReaders {
    pub fn new() -> Self {
        DENIED_READ_ATTEMPTS.with(|attempts| attempts.set(0));
        Self(DENY_RESOURCE_READS.with(|deny| deny.replace(true)))
    }
    pub fn attempts(&self) -> usize {
        DENIED_READ_ATTEMPTS.with(std::cell::Cell::get)
    }
}
#[cfg(any(test, feature = "http-test-support"))]
impl Drop for DenyResourceReaders {
    fn drop(&mut self) {
        DENY_RESOURCE_READS.with(|deny| deny.set(self.0));
    }
}
#[cfg(any(test, feature = "http-test-support"))]
fn check_resource_read() -> io::Result<()> {
    if DENY_RESOURCE_READS.with(std::cell::Cell::get) {
        DENIED_READ_ATTEMPTS.with(|attempts| attempts.set(attempts.get() + 1));
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "test denied resource reader",
        ));
    }
    Ok(())
}
static PREPARATIONS: Mutex<BTreeMap<String, (u64, Instant)>> = Mutex::new(BTreeMap::new());
static NEXT_PREPARATION: AtomicU64 = AtomicU64::new(1);
const MAX_TIMING_SAMPLES: usize = 65_536;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct IoProbeCounters {
    pub runtime_db_connection_opens: u64,
    pub sql_read_statements: u64,
    pub sql_write_statements: u64,
    pub sql_control_statements: u64,
    pub file_open_attempts: u64,
    pub file_read_attempts: u64,
    pub directory_read_attempts: u64,
    /// Returned body bytes, including partial read_to_end results; not OS reads.
    pub file_read_bytes: u64,
    pub file_errors: u64,
    pub timing_samples_dropped: u64,
}

impl IoProbeCounters {
    fn current() -> Self {
        Self {
            runtime_db_connection_opens: DB_OPENS.load(Ordering::Relaxed),
            sql_read_statements: SQL_READS.load(Ordering::Relaxed),
            sql_write_statements: SQL_WRITES.load(Ordering::Relaxed),
            sql_control_statements: SQL_CONTROL.load(Ordering::Relaxed),
            file_open_attempts: FILE_OPENS.load(Ordering::Relaxed),
            file_read_attempts: FILE_READS.load(Ordering::Relaxed),
            directory_read_attempts: DIRECTORY_READS.load(Ordering::Relaxed),
            file_read_bytes: FILE_BYTES.load(Ordering::Relaxed),
            file_errors: FILE_ERRORS.load(Ordering::Relaxed),
            timing_samples_dropped: TIMINGS_DROPPED.load(Ordering::Relaxed),
        }
    }

    fn since(&self, earlier: &Self) -> Self {
        macro_rules! delta {
            ($($field:ident),+ $(,)?) => {
                Self { $($field: self.$field.saturating_sub(earlier.$field)),+ }
            };
        }
        delta!(
            runtime_db_connection_opens,
            sql_read_statements,
            sql_write_statements,
            sql_control_statements,
            file_open_attempts,
            file_read_attempts,
            directory_read_attempts,
            file_read_bytes,
            file_errors,
            timing_samples_dropped,
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TimingKind {
    ContextPreparationToRequest,
    CommitPublication,
    AuditCommitPublication,
    ContextCaptureStage,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContextCaptureMode {
    Preview,
    Admission,
    Execution,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContextCaptureStage {
    OwnerAcquisition,
    TaskPreparation,
    WorkPreparation,
    CompletionDeliveryPreparation,
    IdentityLookup,
    SchedulingPreparation,
    InputPreparation,
    WorkspacePublication,
    DurableCapture,
    ResidentCapture,
    PreviewSchedulerPreflight,
    ContextToolPolicyPreparation,
    PreviewReadyCapture,
    ReadyTurnCapture,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReadyContextOutcome {
    Ready,
    Publication,
    Identity,
    ResourcesNotReady,
    ResourceSourceChanged,
    ResourceWriter,
    ToolPolicy,
    SchedulerCoverage,
    Episodes,
    Input,
    Work,
    Task,
    Scheduling,
    CompletionDelivery,
    PendingRecovery,
    DependenciesChanged,
    Failed,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct ContextCaptureSample {
    pub mode: ContextCaptureMode,
    pub stage: ContextCaptureStage,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ready_outcome: Option<ReadyContextOutcome>,
    pub sql_read_statements: u64,
    pub sql_write_statements: u64,
    pub sql_control_statements: u64,
    /// Time spent acquiring the owner when this stage takes a reservation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_reservation_wait_micros: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TimingSample {
    pub kind: TimingKind,
    pub elapsed_micros: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_capture: Option<ContextCaptureSample>,
}

tokio::task_local! {
    // Scoped to each poll of a measured future. Unrelated work on the same
    // Tokio thread is excluded, as are separately spawned workers.
    static CONTEXT_CAPTURE: Cell<ContextCaptureSample>;
}

impl ContextCaptureMode {
    fn sample(self, stage: ContextCaptureStage) -> Cell<ContextCaptureSample> {
        Cell::new(ContextCaptureSample {
            mode: self,
            stage,
            ready_outcome: None,
            sql_read_statements: 0,
            sql_write_statements: 0,
            sql_control_statements: 0,
            owner_reservation_wait_micros: None,
        })
    }

    pub(crate) async fn measure<T>(
        self,
        stage: ContextCaptureStage,
        future: impl Future<Output = T>,
    ) -> T {
        let Some(started) = start_timer() else {
            return future.await;
        };
        CONTEXT_CAPTURE
            .scope(self.sample(stage), async {
                let result = future.await;
                record_context_capture(started);
                result
            })
            .await
    }

    pub(crate) async fn measure_ready<T>(
        self,
        stage: ContextCaptureStage,
        future: impl Future<Output = T>,
        outcome: impl FnOnce(&T) -> ReadyContextOutcome,
    ) -> T {
        let Some(started) = start_timer() else {
            return future.await;
        };
        CONTEXT_CAPTURE
            .scope(self.sample(stage), async {
                let result = future.await;
                CONTEXT_CAPTURE.with(|current| {
                    let mut sample = current.get();
                    sample.ready_outcome = Some(outcome(&result));
                    current.set(sample);
                });
                record_context_capture(started);
                result
            })
            .await
    }

    pub(crate) fn measure_sync<T>(self, stage: ContextCaptureStage, f: impl FnOnce() -> T) -> T {
        let Some(started) = start_timer() else {
            return f();
        };
        CONTEXT_CAPTURE.sync_scope(self.sample(stage), || {
            let result = f();
            record_context_capture(started);
            result
        })
    }
}

fn record_context_capture(started: Instant) {
    push_timing(
        TimingKind::ContextCaptureStage,
        started.elapsed(),
        Some(CONTEXT_CAPTURE.with(Cell::get)),
    );
}

pub(crate) fn record_context_owner_reserved(started: Option<Instant>) {
    if let Some(started) = started {
        let _ = CONTEXT_CAPTURE.try_with(|current| {
            let mut sample = current.get();
            if matches!(
                sample.stage,
                ContextCaptureStage::OwnerAcquisition
                    | ContextCaptureStage::PreviewSchedulerPreflight
                    | ContextCaptureStage::ReadyTurnCapture
            ) && sample.owner_reservation_wait_micros.is_none()
            {
                sample.owner_reservation_wait_micros = Some(elapsed_micros(started.elapsed()));
                current.set(sample);
            }
        });
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IoProbeReport {
    pub counters: IoProbeCounters,
    pub timing_samples: Vec<TimingSample>,
}

/// Concurrent guards observe the same process traffic; they do not isolate tasks.
/// Reset only after quiescing/warming the workload, and snapshot after its work
/// and background writes finish. Other process traffic is included explicitly.
pub struct IoProbe {
    baseline: IoProbeCounters,
    timing_offset: usize,
}

impl IoProbe {
    pub fn start() -> Self {
        ACTIVE.fetch_add(1, Ordering::AcqRel);
        Self {
            baseline: IoProbeCounters::current(),
            timing_offset: TIMINGS.lock().expect("I/O timings poisoned").len(),
        }
    }

    pub fn reset(&mut self) {
        self.baseline = IoProbeCounters::current();
        self.timing_offset = TIMINGS.lock().expect("I/O timings poisoned").len();
    }

    pub fn snapshot(&self) -> IoProbeReport {
        IoProbeReport {
            counters: IoProbeCounters::current().since(&self.baseline),
            timing_samples: TIMINGS.lock().expect("I/O timings poisoned")[self.timing_offset..]
                .to_vec(),
        }
    }
}

impl Drop for IoProbe {
    fn drop(&mut self) {
        ACTIVE.fetch_sub(1, Ordering::AcqRel);
    }
}

#[cfg(any(test, feature = "http-test-support"))]
pub fn run_isolated_test(module: &str, test_name: &str) -> bool {
    const CHILD_TEST: &str = "HOLON_IO_PROBE_CHILD_TEST";
    let (_, module) = module
        .split_once("::")
        .expect("test module includes crate name");
    let test = format!("{module}::{test_name}");
    if std::env::var(CHILD_TEST).as_deref() == Ok(test.as_str()) {
        return false;
    }
    // The counters include reads by unrelated tests in the same process.
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", &test, "--nocapture"])
        .env(CHILD_TEST, &test)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("test result: ok. 1 passed;"),
        "isolated I/O probe failed: stdout={stdout}, stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    true
}

fn enabled() -> bool {
    ACTIVE.load(Ordering::Acquire) != 0
}

pub(crate) fn record_db_open() {
    if enabled() {
        DB_OPENS.fetch_add(1, Ordering::Relaxed);
    }
}

pub(crate) fn observe_sql_connection(connection: &Connection) -> rusqlite::Result<()> {
    if !enabled() {
        return Ok(());
    }
    // SAFETY: the callback keeps no connection or statement pointers. SQLite
    // calls it synchronously while both are alive; its context pointer is unused.
    let code = unsafe {
        ffi::sqlite3_trace_v2(
            connection.handle(),
            ffi::SQLITE_TRACE_STMT as u32,
            Some(sql_statement),
            std::ptr::null_mut(),
        )
    };
    if code == ffi::SQLITE_OK {
        Ok(())
    } else {
        Err(rusqlite::Error::SqliteFailure(ffi::Error::new(code), None))
    }
}

unsafe extern "C" fn sql_statement(
    event: u32,
    _context: *mut c_void,
    statement: *mut c_void,
    _text: *mut c_void,
) -> c_int {
    if !enabled() || event != ffi::SQLITE_TRACE_STMT as u32 || statement.is_null() {
        return 0;
    }
    let statement = statement.cast::<ffi::sqlite3_stmt>();
    // SAFETY: SQLITE_TRACE_STMT supplies a live sqlite3_stmt for this callback.
    let sql = unsafe { ffi::sqlite3_sql(statement) };
    let control = if sql.is_null() {
        false
    } else {
        // Only inspect the first keyword to exclude transaction control; never
        // expand parameters or retain the SQL text.
        let bytes = unsafe { CStr::from_ptr(sql) }.to_bytes();
        let first = bytes
            .split(|byte| byte.is_ascii_whitespace() || *byte == b';')
            .find(|word| !word.is_empty())
            .unwrap_or_default();
        [
            b"BEGIN".as_slice(),
            b"COMMIT",
            b"END",
            b"ROLLBACK",
            b"SAVEPOINT",
            b"RELEASE",
        ]
        .iter()
        .any(|keyword| first.eq_ignore_ascii_case(keyword))
    };
    let readonly = !control && unsafe { ffi::sqlite3_stmt_readonly(statement) } != 0;
    let total = if control {
        &SQL_CONTROL
    } else if readonly {
        &SQL_READS
    } else {
        &SQL_WRITES
    };
    total.fetch_add(1, Ordering::Relaxed);
    let _ = CONTEXT_CAPTURE.try_with(|current| {
        let mut sample = current.get();
        let count = if control {
            &mut sample.sql_control_statements
        } else if readonly {
            &mut sample.sql_read_statements
        } else {
            &mut sample.sql_write_statements
        };
        *count = count.saturating_add(1);
        current.set(sample);
    });
    0
}

pub(crate) fn read_to_string(path: impl AsRef<Path>) -> io::Result<String> {
    #[cfg(any(test, feature = "http-test-support"))]
    check_resource_read()?;
    let measured = enabled();
    if measured {
        FILE_OPENS.fetch_add(1, Ordering::Relaxed);
        FILE_READS.fetch_add(1, Ordering::Relaxed);
    }
    let result = std::fs::read_to_string(path);
    if measured {
        match &result {
            Ok(body) => {
                FILE_BYTES.fetch_add(body.len() as u64, Ordering::Relaxed);
            }
            Err(_) => {
                FILE_ERRORS.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
    result
}

pub(crate) fn read(path: impl AsRef<Path>) -> io::Result<Vec<u8>> {
    let measured = enabled();
    if measured {
        FILE_OPENS.fetch_add(1, Ordering::Relaxed);
        FILE_READS.fetch_add(1, Ordering::Relaxed);
    }
    let result = std::fs::read(path);
    if measured {
        match &result {
            Ok(body) => {
                FILE_BYTES.fetch_add(body.len() as u64, Ordering::Relaxed);
            }
            Err(_) => {
                FILE_ERRORS.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
    result
}

pub(crate) fn read_dir(path: impl AsRef<Path>) -> io::Result<std::fs::ReadDir> {
    #[cfg(any(test, feature = "http-test-support"))]
    check_resource_read()?;
    let measured = enabled();
    if measured {
        DIRECTORY_READS.fetch_add(1, Ordering::Relaxed);
    }
    let result = std::fs::read_dir(path);
    if measured && result.is_err() {
        FILE_ERRORS.fetch_add(1, Ordering::Relaxed);
    }
    result
}

pub(crate) fn start_timer() -> Option<Instant> {
    enabled().then(Instant::now)
}

pub(crate) fn open_file(path: impl AsRef<Path>) -> io::Result<File> {
    #[cfg(any(test, feature = "http-test-support"))]
    check_resource_read()?;
    let measured = enabled();
    if measured {
        FILE_OPENS.fetch_add(1, Ordering::Relaxed);
    }
    let result = File::open(path);
    if measured && result.is_err() {
        FILE_ERRORS.fetch_add(1, Ordering::Relaxed);
    }
    result
}

pub(crate) fn read_to_end(reader: &mut impl Read, buffer: &mut Vec<u8>) -> io::Result<usize> {
    let measured = enabled();
    if measured {
        FILE_READS.fetch_add(1, Ordering::Relaxed);
    }
    let before = buffer.len();
    let result = reader.read_to_end(buffer);
    if measured {
        FILE_BYTES.fetch_add(
            buffer.len().saturating_sub(before) as u64,
            Ordering::Relaxed,
        );
        if result.is_err() {
            FILE_ERRORS.fetch_add(1, Ordering::Relaxed);
        }
    }
    result
}

pub(crate) fn record_timing(kind: TimingKind, elapsed: Duration) {
    push_timing(kind, elapsed, None);
}

fn elapsed_micros(elapsed: Duration) -> u64 {
    elapsed.as_micros().min(u64::MAX as u128) as u64
}

fn push_timing(kind: TimingKind, elapsed: Duration, context_capture: Option<ContextCaptureSample>) {
    if !enabled() {
        return;
    }
    let mut timings = TIMINGS.lock().expect("I/O timings poisoned");
    if timings.len() == MAX_TIMING_SAMPLES {
        TIMINGS_DROPPED.fetch_add(1, Ordering::Relaxed);
    } else {
        timings.push(TimingSample {
            kind,
            elapsed_micros: elapsed_micros(elapsed),
            context_capture,
        });
    }
}

pub(crate) struct ContextPreparationGuard(Option<(String, u64)>);

pub(crate) fn context_preparation(agent_id: &str) -> ContextPreparationGuard {
    if !enabled() {
        return ContextPreparationGuard(None);
    }
    let nonce = NEXT_PREPARATION.fetch_add(1, Ordering::Relaxed);
    PREPARATIONS
        .lock()
        .expect("context preparation poisoned")
        .insert(agent_id.to_owned(), (nonce, Instant::now()));
    ContextPreparationGuard(Some((agent_id.to_owned(), nonce)))
}

pub(crate) fn context_request_prepared(agent_id: &str) {
    if !enabled() {
        return;
    }
    let preparation = PREPARATIONS
        .lock()
        .expect("context preparation poisoned")
        .remove(agent_id);
    if let Some((_, started)) = preparation {
        record_timing(TimingKind::ContextPreparationToRequest, started.elapsed());
    }
}

impl Drop for ContextPreparationGuard {
    fn drop(&mut self) {
        if let Some((agent_id, nonce)) = &self.0 {
            let mut preparations = PREPARATIONS.lock().expect("context preparation poisoned");
            if preparations
                .get(agent_id)
                .is_some_and(|(current, _)| current == nonce)
            {
                preparations.remove(agent_id);
            }
        }
    }
}

/// Content-free per-request stage timings and row counts for isolated
/// `/api/agents/{agent_id}/work-items` attribution runs (#6160).
///
/// Active only when an `IoProbe` is running, the caller explicitly scopes a
/// request with [`with_work_items_request_trace`], and [`activate_work_items_http_route`]
/// has entered `http::tasks::work_items`. Non-HTTP tool calls and normal
/// runtime traffic perform no timer syscalls or counter updates. Never retains
/// agent IDs, work item IDs, paths, or payload content.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WorkItemsRequestTrace {
    pub handler_total_ns: u64,
    pub host_preflight_ns: u64,
    /// Parent wrapper around `storage.read_block(...)` on `default_array` (or
    /// batched completion evidence read on `format=result`). Nests
    /// `blocking_pool_queue_ns`, `reader_checkout_wait_ns`, `db_read_ns`, and
    /// (on `default_array`) `project_assemble_ns`.
    pub read_block_await_ns: u64,
    pub blocking_pool_queue_ns: u64,
    pub reader_checkout_wait_ns: u64,
    pub db_read_ns: u64,
    pub project_assemble_ns: u64,
    /// Handler-level post-`read_block` slice truncation on `default_array`
    /// (sibling of `read_block_await_ns`, never nested inside `read_block`).
    pub array_truncate_ns: u64,
    pub runtime_acquire_ns: u64,
    /// Parent wrapper around `capture_work_query_snapshot` on `format=result`.
    /// Nests `mutation_owner_wait_ns` (pure reservation acquisition) and
    /// `snapshot_read_prepare_ns` (post-reservation reconciliation, identity
    /// check, and Work/Scheduling snapshot preparation).
    pub snapshot_capture_ns: u64,
    pub mutation_owner_wait_ns: u64,
    pub snapshot_read_prepare_ns: u64,
    pub filter_select_ns: u64,
    pub delivery_summaries_ns: u64,
    pub view_assemble_ns: u64,
    pub json_encode_ns: u64,
    pub db_work_item_rows_read: u64,
    pub db_auxiliary_rows_read: u64,
    pub db_brief_rows_read: u64,
    pub db_transcript_rows_read: u64,
    pub db_message_rows_read: u64,
    pub db_delivery_summary_headers_scanned: u64,
    pub db_delivery_summary_rows_read: u64,
    pub returned_items: u64,
    pub json_bytes: u64,
}

#[derive(Clone)]
pub struct WorkItemsTraceHandle {
    http_route_active: std::sync::Arc<std::sync::atomic::AtomicBool>,
    inner: std::sync::Arc<Mutex<WorkItemsRequestTrace>>,
}

tokio::task_local! {
    static WORK_ITEMS_TRACE: WorkItemsTraceHandle;
}

thread_local! {
    static BLOCKING_WORK_ITEMS_TRACE: std::cell::RefCell<Option<WorkItemsTraceHandle>> =
        const { std::cell::RefCell::new(None) };
}

pub struct BlockingWorkItemsTraceGuard {
    previous: Option<WorkItemsTraceHandle>,
}

impl Drop for BlockingWorkItemsTraceGuard {
    fn drop(&mut self) {
        let prev = self.previous.take();
        BLOCKING_WORK_ITEMS_TRACE.with(|slot| *slot.borrow_mut() = prev);
    }
}

pub async fn with_work_items_request_trace<T>(
    future: impl Future<Output = T>,
) -> (T, WorkItemsRequestTrace) {
    let handle = WorkItemsTraceHandle {
        http_route_active: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        inner: std::sync::Arc::new(Mutex::new(WorkItemsRequestTrace::default())),
    };
    let output = WORK_ITEMS_TRACE.scope(handle.clone(), future).await;
    let snapshot = handle
        .inner
        .lock()
        .expect("work_items trace poisoned")
        .clone();
    (output, snapshot)
}

pub fn activate_work_items_http_route() {
    if !enabled() {
        return;
    }
    if let Ok(handle) = WORK_ITEMS_TRACE.try_with(Clone::clone) {
        handle.http_route_active.store(true, Ordering::Release);
    }
}

pub fn current_work_items_trace() -> Option<WorkItemsTraceHandle> {
    if !enabled() {
        return None;
    }
    if let Ok(handle) = WORK_ITEMS_TRACE.try_with(Clone::clone) {
        return handle
            .http_route_active
            .load(Ordering::Acquire)
            .then_some(handle);
    }
    BLOCKING_WORK_ITEMS_TRACE.with(|slot| {
        slot.borrow().as_ref().and_then(|handle| {
            handle
                .http_route_active
                .load(Ordering::Acquire)
                .then(|| handle.clone())
        })
    })
}

pub fn work_items_trace_timer() -> Option<Instant> {
    current_work_items_trace().map(|_| Instant::now())
}

pub fn enter_blocking_work_items_trace(
    handle: Option<WorkItemsTraceHandle>,
) -> Option<BlockingWorkItemsTraceGuard> {
    let handle = handle?;
    if !handle.http_route_active.load(Ordering::Acquire) {
        return None;
    }
    let previous = BLOCKING_WORK_ITEMS_TRACE.with(|slot| slot.borrow_mut().replace(handle));
    Some(BlockingWorkItemsTraceGuard { previous })
}

pub fn update_work_items_trace(f: impl FnOnce(&mut WorkItemsRequestTrace)) {
    if let Some(handle) = current_work_items_trace() {
        if let Ok(mut guard) = handle.inner.lock() {
            f(&mut guard);
        }
    }
}

pub fn record_work_items_trace(
    started: Option<Instant>,
    f: impl FnOnce(&mut WorkItemsRequestTrace, u64),
) {
    let Some(started) = started else {
        return;
    };
    let elapsed_ns = duration_ns(started.elapsed());
    update_work_items_trace(|trace| f(trace, elapsed_ns));
}

pub fn duration_ns(elapsed: Duration) -> u64 {
    elapsed.as_nanos().min(u128::from(u64::MAX)) as u64
}

#[cfg(holon_lib_test_shard = "d")]
#[cfg(test)]
mod tests;
