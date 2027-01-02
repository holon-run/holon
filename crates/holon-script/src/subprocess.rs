use crate::limits::ScriptLimits;
use crate::protocol::{encode_bounded_frame, HostToWorkerFrame, ProtocolError, WorkerToHostFrame};
use crate::worker::INTERNAL_WORKER_SUBCOMMAND;
use std::io;
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ExitStatus};
#[cfg(all(test, unix))]
use std::sync::atomic::AtomicU32;
use std::sync::atomic::{AtomicBool, Ordering};

#[cfg(all(test, unix))]
pub(crate) static LAST_SPAWNED_PID_FOR_TEST: AtomicU32 = AtomicU32::new(0);
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

#[cfg(unix)]
use crate::protocol::read_bounded_frame;
#[cfg(target_os = "linux")]
use std::fs;
#[cfg(unix)]
use std::io::{BufReader, Write};
#[cfg(unix)]
use std::os::unix::io::AsRawFd;
#[cfg(unix)]
use std::os::unix::process::CommandExt;
#[cfg(unix)]
use std::process::{Command, Stdio};
#[cfg(unix)]
use std::sync::mpsc;

/// Cooperative / forced cancellation handle checked by the parent host on every step and wait.
#[derive(Debug, Clone, Default)]
pub struct CancellationToken {
    cancelled: Arc<AtomicBool>,
}

impl CancellationToken {
    pub fn new() -> Self {
        Self {
            cancelled: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }
}

/// Specifies how to launch the isolated QuickJS worker subprocess.
#[derive(Debug, Clone)]
pub struct WorkerExecutable {
    pub program: PathBuf,
    pub args: Vec<String>,
}

impl WorkerExecutable {
    /// Launches the internal worker subcommand on the given `holon` (or worker) binary:
    /// `<program> __holon-script-worker`.
    pub fn holon_subcommand(program: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
            args: vec![INTERNAL_WORKER_SUBCOMMAND.to_string()],
        }
    }

    /// Custom command & args constructor (used by fault-injection tests for hung/early-EOF subprocesses).
    pub fn custom<I, S>(program: impl Into<PathBuf>, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self {
            program: program.into(),
            args: args.into_iter().map(Into::into).collect(),
        }
    }

    /// Resolves the current running `holon` executable (`std::env::current_exe()`), falling
    /// back to a sibling `holon-script-worker` or `holon` binary when invoked from a Cargo test runner.
    pub fn detect_default() -> Result<Self, io::ErrorKind> {
        if let Ok(explicit) = std::env::var("HOLON_SCRIPT_WORKER_BIN") {
            let p = PathBuf::from(explicit);
            if p.exists() {
                return Ok(Self::holon_subcommand(p));
            }
        }
        let exe = std::env::current_exe().map_err(|e| e.kind())?;

        let is_test_harness = exe
            .parent()
            .and_then(|p| p.file_name())
            .is_some_and(|n| n == "deps");

        if is_test_harness {
            if let Some(profile_dir) = exe.parent().and_then(|p| p.parent()) {
                for candidate_name in ["holon-script-worker", "holon"] {
                    let candidate = profile_dir.join(candidate_name);
                    if candidate.exists() {
                        return Ok(Self::holon_subcommand(candidate));
                    }
                }
            }
        }

        Ok(Self::holon_subcommand(exe))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessAliveState {
    NotPresent,
    Zombie,
    Alive,
}

/// Checks OS process liveness for leak/reaping assertions in tests and watchdogs.
pub fn probe_pid_state(pid: u32) -> ProcessAliveState {
    #[cfg(target_os = "linux")]
    {
        let stat_path = format!("/proc/{}/stat", pid);
        if let Ok(contents) = fs::read_to_string(&stat_path) {
            if let Some(rparen) = contents.rfind(')') {
                let rest = contents[rparen + 1..].trim_start();
                if rest.starts_with('Z') {
                    return ProcessAliveState::Zombie;
                }
            }
            return ProcessAliveState::Alive;
        }
    }
    #[cfg(unix)]
    {
        let rc = unsafe { libc::kill(pid as i32, 0) };
        if rc == -1 && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH) {
            return ProcessAliveState::NotPresent;
        }
        ProcessAliveState::Alive
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        ProcessAliveState::NotPresent
    }
}

/// Reads Linux `/proc/<pid>/status` `VmRSS` and `VmHWM` in KiB when available.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ProcMemorySample {
    pub vm_rss_kib: Option<u64>,
    pub vm_hwm_kib: Option<u64>,
}

pub fn sample_proc_memory(pid: u32) -> ProcMemorySample {
    #[cfg(target_os = "linux")]
    {
        let status_path = format!("/proc/{}/status", pid);
        let Ok(text) = fs::read_to_string(status_path) else {
            return ProcMemorySample::default();
        };
        let mut out = ProcMemorySample::default();
        for line in text.lines() {
            if let Some(rest) = line.strip_prefix("VmRSS:") {
                out.vm_rss_kib = parse_kib_field(rest);
            } else if let Some(rest) = line.strip_prefix("VmHWM:") {
                out.vm_hwm_kib = parse_kib_field(rest);
            }
        }
        out
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = pid;
        ProcMemorySample::default()
    }
}

#[cfg(target_os = "linux")]
fn parse_kib_field(raw: &str) -> Option<u64> {
    raw.split_whitespace().next()?.parse::<u64>().ok()
}

/// Bounded scan ceiling (`262,144`) for the last-resort Unix `[3, rlim_max)` `fcntl` scan
/// when neither Linux `close_range(..., CLOSE_RANGE_CLOEXEC)` nor `/proc/self/fd` (`SYS_getdents64`)
/// is available. If the process's hard FD limit exceeds this ceiling without bulk/directory FD
/// discovery, `WorkerSubprocess::spawn` fails closed and refuses to start rather than truncating at 1024.
pub const MAX_FALLBACK_FD_SCAN: u64 = 262_144;

#[cfg_attr(not(unix), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FdIsolationOptions {
    pub allow_close_range: bool,
    pub allow_proc_fd: bool,
    pub max_fallback_scan: u64,
}

impl Default for FdIsolationOptions {
    fn default() -> Self {
        Self {
            allow_close_range: true,
            allow_proc_fd: true,
            max_fallback_scan: MAX_FALLBACK_FD_SCAN,
        }
    }
}

/// Default synchronous `try_wait` reap window (`500 ms`) after sending `SIGKILL`.
/// If the kernel has not finished tearing down the process within this window, sole ownership
/// of `Child` is transferred to `DeferredReaper` (never dropped unreaped).
pub const DEFAULT_SYNC_REAP_TIMEOUT: Duration = Duration::from_millis(500);

/// Distinguishable reaping outcome for a terminated Worker subprocess.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReapStatus {
    /// Child is still active (`kill_and_reap` has not been invoked yet).
    Running,
    /// `wait` / `try_wait` returned `Ok(Some(_))`; OS PID was synchronously reaped.
    Reaped,
    /// `SIGKILL` was issued, but the OS process had not yet completed kernel exit within
    /// the synchronous reap window; sole `Child` ownership was transferred to `DeferredReaper`.
    DeferredToReaper,
}

#[cfg_attr(not(unix), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum PostSpawnFault {
    #[default]
    None,
    #[cfg(all(test, unix))]
    FailNonblockingSetup,
    #[cfg(all(test, unix))]
    FailStdoutThreadSpawn,
    #[cfg(all(test, unix))]
    FailStderrThreadSpawn,
}

struct DeferredChildEntry {
    pid: u32,
    child: Child,
    reader_thread: Option<JoinHandle<()>>,
    stderr_thread: Option<JoinHandle<()>>,
}

struct DeferredReaper {
    entries: Mutex<Vec<DeferredChildEntry>>,
    wake: Condvar,
    sweeper_running: AtomicBool,
}

static DEFERRED_REAPER: OnceLock<DeferredReaper> = OnceLock::new();

fn deferred_reaper() -> &'static DeferredReaper {
    DEFERRED_REAPER.get_or_init(|| DeferredReaper {
        entries: Mutex::new(Vec::new()),
        wake: Condvar::new(),
        sweeper_running: AtomicBool::new(false),
    })
}

fn try_reap_deferred_entry(entry: &mut DeferredChildEntry) -> bool {
    #[cfg(unix)]
    if entry.pid > 1 {
        unsafe {
            let _ = libc::kill(-(entry.pid as i32), libc::SIGKILL);
        }
    }
    #[cfg(not(unix))]
    let _ = entry.pid;
    let _ = entry.child.kill();
    let exited = match entry.child.try_wait() {
        Ok(Some(_)) => true,
        Ok(None) => false,
        Err(e) => {
            #[cfg(unix)]
            {
                e.raw_os_error() == Some(libc::ECHILD)
            }
            #[cfg(not(unix))]
            {
                let _ = e;
                false
            }
        }
    };
    if exited {
        if entry
            .reader_thread
            .as_ref()
            .is_some_and(|h| h.is_finished())
        {
            if let Some(h) = entry.reader_thread.take() {
                let _ = h.join();
            }
        } else {
            let _ = entry.reader_thread.take();
        }
        if entry
            .stderr_thread
            .as_ref()
            .is_some_and(|h| h.is_finished())
        {
            if let Some(h) = entry.stderr_thread.take() {
                let _ = h.join();
            }
        } else {
            let _ = entry.stderr_thread.take();
        }
    }
    exited
}

impl DeferredReaper {
    fn sweep_locked(entries: &mut Vec<DeferredChildEntry>) {
        entries.retain_mut(|entry| !try_reap_deferred_entry(entry));
    }

    fn hand_off(
        &'static self,
        pid: u32,
        child: Child,
        reader_thread: Option<JoinHandle<()>>,
        stderr_thread: Option<JoinHandle<()>>,
    ) {
        {
            let mut guard = self
                .entries
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            Self::sweep_locked(&mut guard);
            guard.push(DeferredChildEntry {
                pid,
                child,
                reader_thread,
                stderr_thread,
            });
            self.wake.notify_all();
        }

        if !self.sweeper_running.swap(true, Ordering::SeqCst) {
            // Use `thread::Builder` so thread creation failure never panics; if OS refuses to
            // spawn a helper thread, entries remain retained in `self.entries` and are swept
            // opportunistically on subsequent `sweep_once` / `spawn` / `hand_off` calls.
            let spawn_res = thread::Builder::new()
                .name("holon-script-deferred-reaper".to_string())
                .spawn(move || {
                    let mut guard = self
                        .entries
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    loop {
                        Self::sweep_locked(&mut guard);
                        if guard.is_empty() {
                            guard = self
                                .wake
                                .wait(guard)
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                        } else {
                            let (next_guard, _) = self
                                .wake
                                .wait_timeout(guard, Duration::from_millis(5))
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                            guard = next_guard;
                        }
                    }
                });
            if spawn_res.is_err() {
                self.sweeper_running.store(false, Ordering::SeqCst);
            }
        }
    }

    fn sweep_once(&self) -> usize {
        let mut guard = self
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Self::sweep_locked(&mut guard);
        guard.len()
    }
}

/// Performs one non-blocking `try_wait` sweep across any deferred-reap children and returns
/// the number of children still awaiting kernel exit confirmation.
pub fn sweep_deferred_reaper() -> usize {
    deferred_reaper().sweep_once()
}

/// Controlled transport errors (only numeric/enum fields; zero raw payloads or stderr text).
///
/// Platform support contract:
/// - **Linux**: full support (`O_NONBLOCK` + `poll(POLLOUT)` bounded pipe writes; `close_range(CLOSE_RANGE_CLOEXEC)`
///   -> `/proc/self/fd` `SYS_getdents64` -> bounded full `RLIMIT_NOFILE` FD isolation; `PR_SET_PDEATHSIG`).
/// - **Other Unix (macOS / BSD)**: `O_NONBLOCK` + `poll(POLLOUT)` bounded pipe writes and full `[3, rlim_max)`
///   `FD_CLOEXEC` scan supported ONLY when hard `RLIMIT_NOFILE <= 262,144` (otherwise refuses to start).
/// - **Non-Unix**: neither `O_NONBLOCK` + `poll(POLLOUT)` bounded writes nor `FD_CLOEXEC` isolation is
///   implemented; `WorkerSubprocess::spawn` fails closed with `BoundedIoUnsupported` / `FdIsolationUnsupported`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkerTransportError {
    SpawnFailed {
        kind: io::ErrorKind,
    },
    FdIsolationUnsupported,
    BoundedIoUnsupported,
    Cancelled,
    StepWatchdogTimeout {
        timeout_ms: u64,
    },
    Protocol(ProtocolError),
    WorkerCrashed {
        exit_code: Option<i32>,
        signal: Option<i32>,
    },
    EarlyStdoutEof,
}

/// Dedicated single-turn QuickJS worker child process owned by the parent host.
///
/// Immediately assumes custodianship of `Child` upon `Command::spawn()`. All send, receive,
/// early-EOF, and shutdown paths are bounded by absolute deadlines; if synchronous reaping
/// does not observe kernel exit before deadline, sole `Child` ownership is transferred to
/// `DeferredReaper` rather than dropping `Child` unreaped.
pub struct WorkerSubprocess {
    pid: u32,
    child: Option<Child>,
    stdin_pipe: Option<ChildStdin>,
    frame_rx: Option<Receiver<Result<WorkerToHostFrame, ProtocolError>>>,
    reader_thread: Option<JoinHandle<()>>,
    stderr_thread: Option<JoinHandle<()>>,
    reap_status: ReapStatus,
    reap_sync_timeout: Duration,
    #[cfg(all(test, unix))]
    force_defer_sync_reap: bool,
    step_frame_max_bytes: usize,
    bootstrap_frame_max_bytes: usize,
}

impl WorkerSubprocess {
    pub fn spawn(
        executable: &WorkerExecutable,
        limits: &ScriptLimits,
    ) -> Result<Self, WorkerTransportError> {
        Self::spawn_internal(
            executable,
            limits,
            FdIsolationOptions::default(),
            DEFAULT_SYNC_REAP_TIMEOUT,
            PostSpawnFault::None,
        )
    }

    #[cfg(all(test, unix))]
    pub(crate) fn spawn_with_fd_options(
        executable: &WorkerExecutable,
        limits: &ScriptLimits,
        fd_options: FdIsolationOptions,
    ) -> Result<Self, WorkerTransportError> {
        Self::spawn_internal(
            executable,
            limits,
            fd_options,
            DEFAULT_SYNC_REAP_TIMEOUT,
            PostSpawnFault::None,
        )
    }

    #[cfg(not(unix))]
    pub(crate) fn spawn_internal(
        _executable: &WorkerExecutable,
        _limits: &ScriptLimits,
        _fd_options: FdIsolationOptions,
        _reap_sync_timeout: Duration,
        _fault: PostSpawnFault,
    ) -> Result<Self, WorkerTransportError> {
        // Fail closed on non-Unix targets where non-blocking bounded pipe writes and full
        // inherited-FD `CLOEXEC` isolation are not supported.
        Err(WorkerTransportError::BoundedIoUnsupported)
    }

    #[cfg(unix)]
    pub(crate) fn spawn_internal(
        executable: &WorkerExecutable,
        limits: &ScriptLimits,
        fd_options: FdIsolationOptions,
        reap_sync_timeout: Duration,
        fault: PostSpawnFault,
    ) -> Result<Self, WorkerTransportError> {
        let _ = sweep_deferred_reaper();

        let mut cmd = Command::new(&executable.program);
        cmd.args(&executable.args)
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        cmd.process_group(0);
        let parent_pid = unsafe { libc::getpid() };
        unsafe {
            cmd.pre_exec(move || {
                #[cfg(target_os = "linux")]
                {
                    if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 {
                        return Err(io::Error::last_os_error());
                    }
                    if libc::getppid() != parent_pid {
                        libc::_exit(137);
                    }
                }
                let _ = parent_pid;
                ensure_extra_fds_cloexec_os(fd_options)?;
                Ok(())
            });
        }

        let child = cmd
            .spawn()
            .map_err(|e| WorkerTransportError::SpawnFailed { kind: e.kind() })?;
        let pid = child.id();
        #[cfg(test)]
        LAST_SPAWNED_PID_FOR_TEST.store(pid, Ordering::SeqCst);

        // Immediately wrap `child` in custodian `Self` BEFORE any pipe setup or thread creation
        // so initialization failures or unwinding can never leak an unmanaged `Child` or block in `wait()`.
        let mut custodian = Self {
            pid,
            child: Some(child),
            stdin_pipe: None,
            frame_rx: None,
            reader_thread: None,
            stderr_thread: None,
            reap_status: ReapStatus::Running,
            reap_sync_timeout,
            #[cfg(test)]
            force_defer_sync_reap: false,
            step_frame_max_bytes: limits.step_frame_max_bytes(),
            bootstrap_frame_max_bytes: limits.bootstrap_frame_max_bytes(),
        };

        if let Err(err) = custodian.init_pipes_and_threads(fault) {
            let kind = err.kind();
            let _ = custodian.kill_and_reap();
            return Err(WorkerTransportError::SpawnFailed { kind });
        }

        Ok(custodian)
    }

    #[cfg(unix)]
    fn init_pipes_and_threads(&mut self, fault: PostSpawnFault) -> io::Result<()> {
        let _ = fault;
        let child = self
            .child
            .as_mut()
            .ok_or_else(|| io::Error::new(io::ErrorKind::BrokenPipe, "missing child"))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| io::Error::from(io::ErrorKind::BrokenPipe))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| io::Error::from(io::ErrorKind::BrokenPipe))?;
        let mut stderr = child
            .stderr
            .take()
            .ok_or_else(|| io::Error::from(io::ErrorKind::BrokenPipe))?;

        #[cfg(test)]
        if fault == PostSpawnFault::FailNonblockingSetup {
            return Err(io::Error::from_raw_os_error(libc::EINVAL));
        }

        set_fd_nonblocking(stdin.as_raw_fd())?;
        self.stdin_pipe = Some(stdin);

        let step_frame_max_bytes = self.step_frame_max_bytes;
        let (tx, rx) = mpsc::sync_channel::<Result<WorkerToHostFrame, ProtocolError>>(2);

        #[cfg(test)]
        if fault == PostSpawnFault::FailStdoutThreadSpawn {
            return Err(io::Error::from_raw_os_error(libc::EAGAIN));
        }

        let reader_thread = thread::Builder::new()
            .name("holon-script-stdout".to_string())
            .spawn(move || {
                let mut buf_reader = BufReader::new(stdout);
                loop {
                    let res = read_bounded_frame::<_, WorkerToHostFrame>(
                        &mut buf_reader,
                        step_frame_max_bytes,
                    );
                    let is_terminal_err = res.is_err();
                    if matches!(res, Err(ProtocolError::UnexpectedEof)) {
                        break;
                    }
                    if tx.send(res).is_err() || is_terminal_err {
                        break;
                    }
                }
            })?;
        self.frame_rx = Some(rx);
        self.reader_thread = Some(reader_thread);

        #[cfg(test)]
        if fault == PostSpawnFault::FailStderrThreadSpawn {
            return Err(io::Error::from_raw_os_error(libc::EAGAIN));
        }

        let stderr_thread = thread::Builder::new()
            .name("holon-script-stderr".to_string())
            .spawn(move || {
                let _ = io::copy(&mut stderr, &mut io::sink());
            })?;
        self.stderr_thread = Some(stderr_thread);

        Ok(())
    }

    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// Returns `true` strictly after `wait` / `try_wait` has confirmed OS reaping of the child PID.
    pub fn is_reaped(&self) -> bool {
        self.reap_status == ReapStatus::Reaped
    }

    pub fn reap_status(&self) -> ReapStatus {
        self.reap_status
    }

    #[cfg(all(test, unix))]
    pub(crate) fn io_threads_joined(&self) -> bool {
        self.reader_thread.is_none() && self.stderr_thread.is_none()
    }

    #[cfg(all(test, unix))]
    pub(crate) fn set_force_defer_sync_reap_for_test(&mut self) {
        self.force_defer_sync_reap = true;
    }

    /// Sends a frame over non-blocking `stdin` bounded strictly by `timeout` and `cancel`.
    pub fn send_frame_with_watchdog(
        &mut self,
        frame: &HostToWorkerFrame,
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> Result<(), WorkerTransportError> {
        let deadline = Instant::now() + timeout;
        self.send_frame_until_deadline(frame, deadline, timeout.as_millis() as u64, cancel)
    }

    /// Sends a frame over non-blocking `stdin` against a shared absolute `deadline`, re-checking
    /// `Instant::now() >= deadline` before returning `Ok(())`.
    pub fn send_frame_until_deadline(
        &mut self,
        frame: &HostToWorkerFrame,
        deadline: Instant,
        timeout_ms: u64,
        cancel: &CancellationToken,
    ) -> Result<(), WorkerTransportError> {
        if Instant::now() >= deadline {
            let _ = self.kill_and_reap();
            return Err(WorkerTransportError::StepWatchdogTimeout { timeout_ms });
        }

        let max_bytes = match frame {
            HostToWorkerFrame::StartTurn { .. } | HostToWorkerFrame::ValidateCandidate { .. } => {
                self.bootstrap_frame_max_bytes
            }
            _ => self.step_frame_max_bytes,
        };

        let wire = encode_bounded_frame(frame, max_bytes).map_err(|err| {
            let _ = self.kill_and_reap();
            WorkerTransportError::Protocol(err)
        })?;

        self.write_raw_until_deadline(&wire, deadline, timeout_ms, cancel)
    }

    #[cfg(not(unix))]
    fn write_raw_until_deadline(
        &mut self,
        _wire: &[u8],
        _deadline: Instant,
        _timeout_ms: u64,
        _cancel: &CancellationToken,
    ) -> Result<(), WorkerTransportError> {
        let _ = self.kill_and_reap();
        Err(WorkerTransportError::BoundedIoUnsupported)
    }

    #[cfg(unix)]
    fn write_raw_until_deadline(
        &mut self,
        wire: &[u8],
        deadline: Instant,
        timeout_ms: u64,
        cancel: &CancellationToken,
    ) -> Result<(), WorkerTransportError> {
        let mut written = 0usize;

        while written < wire.len() {
            if cancel.is_cancelled() {
                let _ = self.kill_and_reap();
                return Err(WorkerTransportError::Cancelled);
            }
            let now = Instant::now();
            if now >= deadline {
                let _ = self.kill_and_reap();
                return Err(WorkerTransportError::StepWatchdogTimeout { timeout_ms });
            }

            let Some(ref mut stdin) = self.stdin_pipe else {
                let _ = self.kill_and_reap();
                return Err(WorkerTransportError::WorkerCrashed {
                    exit_code: None,
                    signal: None,
                });
            };

            match stdin.write(&wire[written..]) {
                Ok(0) => {
                    let err = self.harvest_crash_or_kill(Duration::from_millis(20));
                    return Err(err);
                }
                Ok(n) => {
                    written += n;
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    let rem = deadline.saturating_duration_since(Instant::now());
                    if rem.is_zero() {
                        let _ = self.kill_and_reap();
                        return Err(WorkerTransportError::StepWatchdogTimeout { timeout_ms });
                    }
                    poll_fd_writable(stdin.as_raw_fd(), rem.min(Duration::from_millis(4)));
                }
                Err(e) if e.kind() == io::ErrorKind::BrokenPipe => {
                    let err = self.harvest_crash_or_kill(Duration::from_millis(20));
                    return Err(err);
                }
                Err(e) => {
                    let kind = e.kind();
                    let _ = self.kill_and_reap();
                    return Err(WorkerTransportError::Protocol(ProtocolError::Io { kind }));
                }
            }
        }

        // Re-check shared absolute deadline BEFORE reporting send completion.
        if Instant::now() >= deadline {
            let _ = self.kill_and_reap();
            return Err(WorkerTransportError::StepWatchdogTimeout { timeout_ms });
        }
        Ok(())
    }

    /// Receives a frame from `stdout` bounded strictly by `timeout` and `cancel`.
    pub fn recv_frame_with_watchdog(
        &mut self,
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> Result<WorkerToHostFrame, WorkerTransportError> {
        let deadline = Instant::now() + timeout;
        self.recv_frame_until_deadline(deadline, timeout.as_millis() as u64, cancel)
    }

    /// Receives a frame from `stdout` against a shared absolute `deadline`, re-checking
    /// `Instant::now() >= deadline` right before accepting and returning `Ok(frame)`.
    pub fn recv_frame_until_deadline(
        &mut self,
        deadline: Instant,
        timeout_ms: u64,
        cancel: &CancellationToken,
    ) -> Result<WorkerToHostFrame, WorkerTransportError> {
        let poll_quantum = Duration::from_millis(4);

        loop {
            if cancel.is_cancelled() {
                let _ = self.kill_and_reap();
                return Err(WorkerTransportError::Cancelled);
            }

            let now = Instant::now();
            if now >= deadline {
                let _ = self.kill_and_reap();
                return Err(WorkerTransportError::StepWatchdogTimeout { timeout_ms });
            }

            let wait_slice = (deadline - now).min(poll_quantum);
            let recv_res = match self.frame_rx.as_ref() {
                Some(rx) => rx.recv_timeout(wait_slice),
                None => Err(RecvTimeoutError::Disconnected),
            };
            match recv_res {
                Ok(Ok(frame)) => {
                    if Instant::now() >= deadline {
                        let _ = self.kill_and_reap();
                        return Err(WorkerTransportError::StepWatchdogTimeout { timeout_ms });
                    }
                    if cancel.is_cancelled() {
                        let _ = self.kill_and_reap();
                        return Err(WorkerTransportError::Cancelled);
                    }
                    return Ok(frame);
                }
                Ok(Err(proto_err)) => {
                    let _ = self.kill_and_reap();
                    return Err(WorkerTransportError::Protocol(proto_err));
                }
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    let grace = remaining.min(Duration::from_millis(25));
                    return Err(self.harvest_crash_or_kill(grace));
                }
            }
        }
    }

    /// Attempts a brief bounded `Shutdown` frame write + bounded exit poll, then forcibly `SIGKILL`s & reaps.
    pub fn graceful_shutdown_or_kill(&mut self) -> ReapStatus {
        if self.reap_status == ReapStatus::Running {
            if let Ok(wire) =
                encode_bounded_frame(&HostToWorkerFrame::Shutdown, self.step_frame_max_bytes)
            {
                let no_cancel = CancellationToken::new();
                let dl = Instant::now() + Duration::from_millis(15);
                let _ = self.write_raw_until_deadline(&wire, dl, 15, &no_cancel);
            }
            self.stdin_pipe.take();
            if let Some(ref mut child) = self.child {
                let grace_deadline = Instant::now() + Duration::from_millis(20);
                while Instant::now() < grace_deadline {
                    if let Ok(Some(_)) = child.try_wait() {
                        self.reap_status = ReapStatus::Reaped;
                        break;
                    }
                    thread::sleep(Duration::from_millis(1));
                }
            }
            if self.reap_status == ReapStatus::Reaped {
                self.child.take();
                self.frame_rx.take();
                self.join_io_threads_bounded();
                return ReapStatus::Reaped;
            }
        }
        self.kill_and_reap()
    }

    fn join_io_threads_bounded(&mut self) {
        let join_deadline = Instant::now() + Duration::from_millis(50);
        while Instant::now() < join_deadline {
            let r_done = self.reader_thread.as_ref().is_none_or(|h| h.is_finished());
            let e_done = self.stderr_thread.as_ref().is_none_or(|h| h.is_finished());
            if r_done && e_done {
                break;
            }
            thread::sleep(Duration::from_millis(1));
        }
        if self.reader_thread.as_ref().is_some_and(|h| h.is_finished()) {
            if let Some(handle) = self.reader_thread.take() {
                let _ = handle.join();
            }
        } else {
            let _ = self.reader_thread.take();
        }
        if self.stderr_thread.as_ref().is_some_and(|h| h.is_finished()) {
            if let Some(handle) = self.stderr_thread.take() {
                let _ = handle.join();
            }
        } else {
            let _ = self.stderr_thread.take();
        }
    }

    /// Forcibly terminates the child (and its process group) via `SIGKILL`, disconnects the
    /// bounded `stdout` channel BEFORE joining reader threads, and either marks `ReapStatus::Reaped`
    /// when `try_wait()` confirms exit, or transfers sole `Child` ownership to `DeferredReaper`
    /// as `ReapStatus::DeferredToReaper` (never dropping `Child` unreaped).
    pub fn kill_and_reap(&mut self) -> ReapStatus {
        self.stdin_pipe.take();
        self.frame_rx.take();

        if self.reap_status != ReapStatus::Running {
            return self.reap_status;
        }

        let Some(mut child) = self.child.take() else {
            return self.reap_status;
        };

        let mut reaped = false;
        #[cfg(all(test, unix))]
        let skip_sync = self.force_defer_sync_reap;
        #[cfg(not(all(test, unix)))]
        let skip_sync = false;

        if skip_sync {
            let mut target = RealChildProcess {
                pid: self.pid,
                child: &mut child,
            };
            target.send_sigkill();
        } else {
            let mut target = RealChildProcess {
                pid: self.pid,
                child: &mut child,
            };
            let _ = reap_with_wait_target(&mut reaped, &mut target, self.reap_sync_timeout);
        }

        if reaped {
            self.reap_status = ReapStatus::Reaped;
            self.join_io_threads_bounded();
            ReapStatus::Reaped
        } else {
            self.reap_status = ReapStatus::DeferredToReaper;
            deferred_reaper().hand_off(
                self.pid,
                child,
                self.reader_thread.take(),
                self.stderr_thread.take(),
            );
            ReapStatus::DeferredToReaper
        }
    }

    /// Polls `try_wait()` for up to `grace` after early pipe disconnect; if the child is still
    /// running after closing stdout, forcibly `SIGKILL`s & reaps it as `EarlyStdoutEof`.
    fn harvest_crash_or_kill(&mut self, grace: Duration) -> WorkerTransportError {
        self.stdin_pipe.take();
        let deadline = Instant::now() + grace;
        let mut observed_status: Option<ExitStatus> = None;

        if let Some(ref mut child) = self.child {
            loop {
                match child.try_wait() {
                    Ok(Some(st)) => {
                        observed_status = Some(st);
                        break;
                    }
                    Ok(None) => {
                        if Instant::now() >= deadline {
                            break;
                        }
                        thread::sleep(Duration::from_millis(1));
                    }
                    Err(_) => break,
                }
            }
        }

        if let Some(st) = observed_status {
            self.child.take();
            self.frame_rx.take();
            self.reap_status = ReapStatus::Reaped;
            self.join_io_threads_bounded();
            return WorkerTransportError::WorkerCrashed {
                exit_code: st.code(),
                signal: status_signal(&st),
            };
        }

        // Child closed stdout/stdin without exiting -> kill & reap immediately!
        let _ = self.kill_and_reap();
        WorkerTransportError::EarlyStdoutEof
    }
}

impl Drop for WorkerSubprocess {
    fn drop(&mut self) {
        let _ = self.kill_and_reap();
    }
}

pub(crate) trait ChildWaitTarget {
    fn try_wait_reap(&mut self) -> io::Result<bool>;
    fn send_sigkill(&mut self);
}

struct RealChildProcess<'a> {
    pid: u32,
    child: &'a mut Child,
}

impl ChildWaitTarget for RealChildProcess<'_> {
    fn try_wait_reap(&mut self) -> io::Result<bool> {
        self.child.try_wait().map(|opt| opt.is_some())
    }

    fn send_sigkill(&mut self) {
        #[cfg(unix)]
        if self.pid > 1 {
            unsafe {
                let _ = libc::kill(-(self.pid as i32), libc::SIGKILL);
            }
        }
        #[cfg(not(unix))]
        let _ = self.pid;
        let _ = self.child.kill();
    }
}

/// Sets `*reaped = true` ONLY when `target.try_wait_reap()` returns `Ok(true)`.
/// If `try_wait_reap` returns `Ok(false)` or `Err(_)` through `timeout`, `*reaped` stays `false`.
pub(crate) fn reap_with_wait_target<T: ChildWaitTarget>(
    reaped: &mut bool,
    target: &mut T,
    timeout: Duration,
) -> bool {
    if *reaped {
        return true;
    }
    if matches!(target.try_wait_reap(), Ok(true)) {
        *reaped = true;
        return true;
    }

    target.send_sigkill();
    let deadline = Instant::now() + timeout;
    loop {
        if matches!(target.try_wait_reap(), Ok(true)) {
            *reaped = true;
            return true;
        }
        if Instant::now() >= deadline {
            break;
        }
        thread::sleep(Duration::from_millis(1));
    }
    if matches!(target.try_wait_reap(), Ok(true)) {
        *reaped = true;
    }
    *reaped
}

fn status_signal(status: &ExitStatus) -> Option<i32> {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        status.signal()
    }
    #[cfg(not(unix))]
    {
        let _ = status;
        None
    }
}

#[cfg(unix)]
fn set_fd_nonblocking(fd: libc::c_int) -> io::Result<()> {
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 {
        return Err(io::Error::last_os_error());
    }
    if unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(unix)]
fn poll_fd_writable(fd: libc::c_int, timeout: Duration) {
    let mut pfd = libc::pollfd {
        fd,
        events: libc::POLLOUT,
        revents: 0,
    };
    let ms = timeout.as_millis().clamp(1, 50) as libc::c_int;
    unsafe {
        let _ = libc::poll(&mut pfd, 1, ms);
    }
}

/// Abstraction over async-signal-safe FD isolation syscalls so degraded fallback and failure
/// refusal paths can be unit-tested deterministically alongside real OS subprocess tests.
#[cfg(unix)]
pub(crate) trait FdSyscallOps {
    /// Attempts kernel bulk `close_range(3, u32::MAX, CLOSE_RANGE_CLOEXEC)`.
    /// Returns `Ok(true)` if supported and succeeded, `Ok(false)` if unavailable/rejected so
    /// caller must fall back to full enumeration.
    fn try_close_range_cloexec(&mut self) -> io::Result<bool>;

    /// Attempts to enumerate every currently open FD `>= 3` (e.g., via Linux `/proc/self/fd`
    /// `SYS_getdents64` using a stack buffer) and invoke `visit(fd)`.
    /// Returns `Ok(true)` if full enumeration completed, `Ok(false)` if `/proc/self/fd` is not
    /// mounted/supported on this target, or `Err(e)` on any `visit(fd)` or read error.
    fn try_enumerate_open_fds(
        &mut self,
        visit: &mut dyn FnMut(&mut Self, libc::c_int) -> io::Result<()>,
    ) -> io::Result<bool>;

    /// Returns the process's hard FD ceiling (`RLIMIT_NOFILE.rlim_max`), or `None` if unbounded
    /// (`RLIM_INFINITY`) / unknown.
    fn query_hard_fd_ceiling(&mut self) -> io::Result<Option<u64>>;

    fn fcntl_getfd(&mut self, fd: libc::c_int) -> io::Result<libc::c_int>;

    fn fcntl_setfd(&mut self, fd: libc::c_int, flags: libc::c_int) -> io::Result<()>;
}

#[cfg(unix)]
fn mark_single_fd_cloexec<O: FdSyscallOps>(
    ops: &mut O,
    fd: libc::c_int,
    allow_ebadf: bool,
) -> io::Result<()> {
    match ops.fcntl_getfd(fd) {
        Ok(flags) => {
            if (flags & libc::FD_CLOEXEC) == 0 {
                ops.fcntl_setfd(fd, flags | libc::FD_CLOEXEC)?;
            }
            Ok(())
        }
        Err(e) => {
            if allow_ebadf && e.raw_os_error() == Some(libc::EBADF) {
                Ok(())
            } else {
                Err(e)
            }
        }
    }
}

/// Fail-closed FD `CLOEXEC` isolation for all inherited descriptors `>= 3`.
///
/// - Never truncates scans at `1024`.
/// - Never swallows `fcntl(F_GETFD / F_SETFD)` errors.
/// - Refuses to start (`Err`) when neither `close_range` nor `/proc/self/fd` succeeds and the
///   process's hard `RLIMIT_NOFILE` ceiling is unbounded or exceeds `options.max_fallback_scan`.
#[cfg(unix)]
pub(crate) fn apply_fd_isolation_with_ops<O: FdSyscallOps>(
    options: FdIsolationOptions,
    ops: &mut O,
) -> io::Result<()> {
    if options.allow_close_range && ops.try_close_range_cloexec()? {
        return Ok(());
    }

    if options.allow_proc_fd {
        let mut proc_err: Option<io::Error> = None;
        let enumerated = {
            let mut visit = |ops_inner: &mut O, fd: libc::c_int| -> io::Result<()> {
                if fd >= 3 {
                    // Every FD yielded by `/proc/self/fd` is live in this forked process;
                    // any `fcntl` failure fails closed immediately.
                    if let Err(e) = mark_single_fd_cloexec(ops_inner, fd, false) {
                        proc_err = Some(io::Error::from_raw_os_error(
                            e.raw_os_error().unwrap_or(libc::EIO),
                        ));
                        return Err(e);
                    }
                }
                Ok(())
            };
            ops.try_enumerate_open_fds(&mut visit)
        };
        if let Some(err) = proc_err {
            return Err(err);
        }
        if enumerated? {
            return Ok(());
        }
    }

    let Some(hard_max) = ops.query_hard_fd_ceiling()? else {
        return Err(io::Error::from_raw_os_error(libc::EMFILE));
    };
    if hard_max <= 3 || hard_max > options.max_fallback_scan || hard_max > (libc::c_int::MAX as u64)
    {
        return Err(io::Error::from_raw_os_error(libc::EMFILE));
    }

    let upper = hard_max as libc::c_int;
    for fd in 3..upper {
        mark_single_fd_cloexec(ops, fd, true)?;
    }
    Ok(())
}

#[cfg(unix)]
struct RealUnixFdOps;

#[cfg(unix)]
impl FdSyscallOps for RealUnixFdOps {
    fn try_close_range_cloexec(&mut self) -> io::Result<bool> {
        #[cfg(target_os = "linux")]
        unsafe {
            const CLOSE_RANGE_CLOEXEC: libc::c_uint = 1 << 2;
            let rc = libc::syscall(
                libc::SYS_close_range,
                3 as libc::c_uint,
                libc::c_uint::MAX,
                CLOSE_RANGE_CLOEXEC,
            );
            if rc == 0 {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn try_enumerate_open_fds(
        &mut self,
        visit: &mut dyn FnMut(&mut Self, libc::c_int) -> io::Result<()>,
    ) -> io::Result<bool> {
        #[cfg(target_os = "linux")]
        unsafe {
            #[repr(align(8))]
            struct AlignedDirentBuf([u8; 4096]);

            let dir_fd = libc::open(
                b"/proc/self/fd\0".as_ptr() as *const libc::c_char,
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
            );
            if dir_fd < 0 {
                return Ok(false);
            }

            let mut buf = AlignedDirentBuf([0u8; 4096]);
            let mut seen_any = false;

            loop {
                let nread = libc::syscall(
                    libc::SYS_getdents64,
                    dir_fd,
                    buf.0.as_mut_ptr(),
                    buf.0.len(),
                );
                if nread < 0 {
                    let err = io::Error::last_os_error();
                    if err.raw_os_error() == Some(libc::EINTR) {
                        continue;
                    }
                    let _ = libc::close(dir_fd);
                    return Err(err);
                }
                if nread == 0 {
                    break;
                }

                let total = nread as usize;
                let mut pos = 0usize;
                while pos + 19 < total {
                    let reclen = u16::from_ne_bytes([buf.0[pos + 16], buf.0[pos + 17]]) as usize;
                    if reclen < 20 || pos + reclen > total {
                        let _ = libc::close(dir_fd);
                        return Err(io::Error::from_raw_os_error(libc::EIO));
                    }
                    let name_area = &buf.0[pos + 19..pos + reclen];
                    let nul = name_area
                        .iter()
                        .position(|&b| b == 0)
                        .unwrap_or(name_area.len());
                    let name = &name_area[..nul];
                    pos += reclen;

                    if name == b"." || name == b".." {
                        continue;
                    }
                    seen_any = true;
                    if name.is_empty() {
                        let _ = libc::close(dir_fd);
                        return Err(io::Error::from_raw_os_error(libc::EIO));
                    }

                    let mut parsed: u64 = 0;
                    for &b in name {
                        if !b.is_ascii_digit() {
                            let _ = libc::close(dir_fd);
                            return Err(io::Error::from_raw_os_error(libc::EIO));
                        }
                        parsed = parsed
                            .checked_mul(10)
                            .and_then(|v| v.checked_add((b - b'0') as u64))
                            .ok_or_else(|| io::Error::from_raw_os_error(libc::EIO))?;
                    }
                    if parsed > (libc::c_int::MAX as u64) {
                        let _ = libc::close(dir_fd);
                        return Err(io::Error::from_raw_os_error(libc::EIO));
                    }

                    let fd = parsed as libc::c_int;
                    if fd >= 3 && fd != dir_fd {
                        if let Err(e) = visit(self, fd) {
                            let _ = libc::close(dir_fd);
                            return Err(e);
                        }
                    }
                }
            }

            let _ = libc::close(dir_fd);
            return Ok(seen_any);
        }

        #[cfg(not(target_os = "linux"))]
        {
            let _ = visit;
            Ok(false)
        }
    }

    fn query_hard_fd_ceiling(&mut self) -> io::Result<Option<u64>> {
        let mut rlim = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        let rc = unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut rlim) };
        if rc != 0 {
            return Err(io::Error::last_os_error());
        }
        if rlim.rlim_max == libc::RLIM_INFINITY || rlim.rlim_cur == libc::RLIM_INFINITY {
            return Ok(None);
        }
        let max_val = (rlim.rlim_max as u64).max(rlim.rlim_cur as u64);
        if max_val == 0 {
            return Ok(None);
        }
        Ok(Some(max_val))
    }

    fn fcntl_getfd(&mut self, fd: libc::c_int) -> io::Result<libc::c_int> {
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
        if flags < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(flags)
        }
    }

    fn fcntl_setfd(&mut self, fd: libc::c_int, flags: libc::c_int) -> io::Result<()> {
        let rc = unsafe { libc::fcntl(fd, libc::F_SETFD, flags) };
        if rc < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }
}

#[cfg(unix)]
unsafe fn ensure_extra_fds_cloexec_os(options: FdIsolationOptions) -> io::Result<()> {
    let mut ops = RealUnixFdOps;
    apply_fd_isolation_with_ops(options, &mut ops)
}

#[cfg(test)]
mod tests;
