use crate::limits::ScriptLimits;
use crate::protocol::{encode_bounded_frame, HostToWorkerFrame, ProtocolError, WorkerToHostFrame};
use crate::worker::INTERNAL_WORKER_SUBCOMMAND;
use std::io;
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ExitStatus};
#[cfg(test)]
use std::sync::atomic::AtomicU32;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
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

/// Provably complete inherited-FD `CLOEXEC` options (`close_range` primary, `/proc/self/fd` fallback).
#[cfg_attr(not(unix), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FdIsolationOptions {
    pub allow_close_range: bool,
    pub allow_proc_fd: bool,
    #[cfg(all(test, unix))]
    pub lower_rlimit_nofile_in_child: Option<u64>,
}

impl Default for FdIsolationOptions {
    fn default() -> Self {
        Self {
            allow_close_range: true,
            allow_proc_fd: true,
            #[cfg(all(test, unix))]
            lower_rlimit_nofile_in_child: None,
        }
    }
}

/// Default synchronous `try_wait` reap window (`500 ms`) after sending `SIGKILL`.
/// If the kernel has not finished tearing down the process within this window, sole ownership
/// of `Child` is transferred to `DeferredReaper` (never dropped unreaped).
pub(crate) const DEFAULT_SYNC_REAP_TIMEOUT: Duration = Duration::from_millis(500);

/// Distinguishable internal reaping outcome for a terminated Worker subprocess.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReapStatus {
    /// Child is still active (`kill_and_reap` has not been invoked yet).
    Running,
    /// `try_wait` returned `Ok(Some(_))` AND all spawned I/O threads were synchronously joined.
    Reaped,
    /// `try_wait` returned `ECHILD` (lost wait ownership; terminal for child wait without
    /// claiming wait success) AND all spawned I/O threads were synchronously joined.
    WaitLost,
    /// Child wait and/or I/O thread `join()` had not yet completed within the synchronous
    /// window; sole remaining ownership was transferred to `DeferredReaper`.
    DeferredToReaper,
}

/// Unified terminal/non-terminal child `wait` classification shared by synchronous reaping
/// and background `DeferredReaper`.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ChildWaitState {
    /// Child exit has not yet been confirmed (`Ok(None)` or transient `try_wait` error).
    Unwaited = 0,
    /// `try_wait` genuinely returned `Ok(Some(_))`; OS wait succeeded (`is_reaped() == true`).
    Waited = 1,
    /// `try_wait` returned `ECHILD`; wait ownership was lost externally. Terminal for child wait
    /// (stops signaling and stops `try_wait` retries), NEVER reported as wait success
    /// (`is_reaped() == false`), while I/O threads are still joined.
    WaitLostEchild = 2,
}

impl ChildWaitState {
    fn from_u8(raw: u8) -> Self {
        match raw {
            1 => Self::Waited,
            2 => Self::WaitLostEchild,
            _ => Self::Unwaited,
        }
    }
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

#[cfg_attr(not(unix), allow(dead_code))]
#[derive(Default)]
pub(crate) struct SpawnTestConfig {
    pub fd_options: FdIsolationOptions,
    pub reap_sync_timeout: Option<Duration>,
    pub join_sync_timeout: Option<Duration>,
    pub fault: PostSpawnFault,
    #[cfg(test)]
    pub fail_reaper_start: bool,
    #[cfg(test)]
    pub spawned_pid_out: Option<Arc<AtomicU32>>,
    #[cfg(test)]
    pub io_exit_gate: Option<Arc<(Mutex<bool>, Condvar)>>,
    #[cfg(test)]
    pub reaper_hold_gate: Option<Arc<AtomicBool>>,
    #[cfg(test)]
    pub force_defer_sync_reap: bool,
}

/// Default synchronous `is_finished()` join window (`50 ms`) for `stdout` / `stderr` I/O threads.
pub(crate) const DEFAULT_SYNC_JOIN_TIMEOUT: Duration = Duration::from_millis(50);

/// Tracks child `wait` classification (`ChildWaitState`) SEPARATELY from genuine I/O thread exit
/// and completed `JoinHandle::join()` execution (`stdout_joined` / `stderr_joined`).
#[derive(Default)]
pub(crate) struct IoThreadLifecycle {
    child_wait_state: AtomicU8,
    sigkill_sent: AtomicBool,
    in_deferred_reaper: AtomicBool,
    stdout_spawned: AtomicBool,
    stdout_exited: AtomicBool,
    stdout_joined: AtomicBool,
    stderr_spawned: AtomicBool,
    stderr_exited: AtomicBool,
    stderr_joined: AtomicBool,
    joined_by_background_reaper: AtomicBool,
    #[cfg(test)]
    exit_gate: Option<Arc<(Mutex<bool>, Condvar)>>,
    #[cfg(test)]
    reaper_hold_gate: Option<Arc<AtomicBool>>,
}

impl IoThreadLifecycle {
    #[cfg(test)]
    fn with_test_gates(
        exit_gate: Option<Arc<(Mutex<bool>, Condvar)>>,
        reaper_hold_gate: Option<Arc<AtomicBool>>,
    ) -> Self {
        Self {
            exit_gate,
            reaper_hold_gate,
            ..Self::default()
        }
    }

    pub(crate) fn child_wait_state(&self) -> ChildWaitState {
        ChildWaitState::from_u8(self.child_wait_state.load(Ordering::SeqCst))
    }

    fn set_child_wait_state(&self, state: ChildWaitState) {
        self.child_wait_state.store(state as u8, Ordering::SeqCst);
    }

    pub(crate) fn is_child_waited(&self) -> bool {
        self.child_wait_state() == ChildWaitState::Waited
    }

    #[cfg(test)]
    pub(crate) fn is_pending_in_deferred_reaper(&self) -> bool {
        self.in_deferred_reaper.load(Ordering::SeqCst)
    }

    #[cfg(test)]
    pub(crate) fn was_joined_by_background_reaper(&self) -> bool {
        self.joined_by_background_reaper.load(Ordering::SeqCst)
    }

    #[cfg(test)]
    pub(crate) fn all_exited(&self) -> bool {
        let out_ok = !self.stdout_spawned.load(Ordering::SeqCst)
            || self.stdout_exited.load(Ordering::SeqCst);
        let err_ok = !self.stderr_spawned.load(Ordering::SeqCst)
            || self.stderr_exited.load(Ordering::SeqCst);
        out_ok && err_ok
    }

    pub(crate) fn all_joined(&self) -> bool {
        let out_ok = !self.stdout_spawned.load(Ordering::SeqCst)
            || self.stdout_joined.load(Ordering::SeqCst);
        let err_ok = !self.stderr_spawned.load(Ordering::SeqCst)
            || self.stderr_joined.load(Ordering::SeqCst);
        out_ok && err_ok
    }

    #[cfg(test)]
    fn is_reaper_gate_open(&self) -> bool {
        self.reaper_hold_gate
            .as_ref()
            .is_none_or(|flag| flag.load(Ordering::SeqCst))
    }

    #[cfg(test)]
    fn wait_exit_gate_if_set(&self) {
        if let Some(ref pair) = self.exit_gate {
            let (lock, cvar) = &**pair;
            let mut open = lock.lock().unwrap_or_else(|p| p.into_inner());
            while !*open {
                open = cvar.wait(open).unwrap_or_else(|p| p.into_inner());
            }
        }
    }
}

#[cfg_attr(not(any(unix, test)), allow(dead_code))]
struct IoThreadExitGuard {
    lifecycle: Arc<IoThreadLifecycle>,
    is_stdout: bool,
}

impl Drop for IoThreadExitGuard {
    fn drop(&mut self) {
        #[cfg(test)]
        self.lifecycle.wait_exit_gate_if_set();
        if self.is_stdout {
            self.lifecycle.stdout_exited.store(true, Ordering::SeqCst);
        } else {
            self.lifecycle.stderr_exited.store(true, Ordering::SeqCst);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct WaitedExitInfo {
    pub exit_code: Option<i32>,
    pub signal: Option<i32>,
}

pub(crate) trait ChildWaitTarget {
    fn try_wait_poll(&mut self) -> io::Result<Option<WaitedExitInfo>>;
    fn send_sigkill(&mut self);
}

pub(crate) enum ChildHandle {
    #[cfg_attr(not(unix), allow(dead_code))]
    Real { pid: u32, child: Child },
    #[cfg(test)]
    Injected(Box<dyn ChildWaitTarget + Send>),
}

impl ChildHandle {
    #[cfg(unix)]
    fn stdio_child_mut(&mut self) -> Option<&mut Child> {
        match self {
            Self::Real { child, .. } => Some(child),
            #[cfg(test)]
            Self::Injected(_) => None,
        }
    }
}

impl ChildWaitTarget for ChildHandle {
    fn try_wait_poll(&mut self) -> io::Result<Option<WaitedExitInfo>> {
        match self {
            Self::Real { child, .. } => child.try_wait().map(|opt| {
                opt.map(|st| WaitedExitInfo {
                    exit_code: st.code(),
                    signal: status_signal(&st),
                })
            }),
            #[cfg(test)]
            Self::Injected(inner) => inner.try_wait_poll(),
        }
    }

    fn send_sigkill(&mut self) {
        match self {
            Self::Real { pid, child } => {
                #[cfg(unix)]
                if *pid > 1 {
                    unsafe {
                        let _ = libc::kill(-(*pid as i32), libc::SIGKILL);
                    }
                }
                #[cfg(not(unix))]
                let _ = pid;
                let _ = child.kill();
            }
            #[cfg(test)]
            Self::Injected(inner) => inner.send_sigkill(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ChildStepOutcome {
    /// `try_wait` returned `Ok(Some(info))`: child process was genuinely reaped by OS `wait`.
    Waited(WaitedExitInfo),
    /// `try_wait` returned `ECHILD`: wait ownership lost; terminal (do NOT signal, do NOT retry).
    LostOwnershipEchild,
    /// `try_wait` returned `Ok(None)`: child confirmed still running (signal sent once if `kill_if_running`).
    StillRunning,
    /// `try_wait` returned a transient error (e.g. `EINTR`): do NOT signal on unconfirmed state;
    /// caller retries boundedly or hands off to `DeferredReaper`.
    TransientError,
}

fn is_echild_error(err: &io::Error) -> bool {
    #[cfg(unix)]
    {
        err.raw_os_error() == Some(libc::ECHILD)
    }
    #[cfg(not(unix))]
    {
        let _ = err;
        false
    }
}

/// Unified single-step `try_wait` classification and conditional `SIGKILL` dispatch shared by
/// synchronous reaping (`WorkerSubprocess`) and deferred reaping (`DeferredReaper`):
/// - Sends `SIGKILL` ONLY when `try_wait_poll()` returned `Ok(None)` confirming the child is
///   still running, and at most once (`sigkill_sent`).
/// - Reports `Waited` ONLY when `try_wait_poll()` returned `Ok(Some(_))`.
/// - Classifies `ECHILD` as `LostOwnershipEchild` (never sends `SIGKILL`, stops retries).
/// - Classifies other errors (e.g. `EINTR`) as `TransientError` without signaling.
pub(crate) fn step_child_wait<T: ChildWaitTarget + ?Sized>(
    target: &mut T,
    sigkill_sent: &AtomicBool,
    kill_if_running: bool,
) -> ChildStepOutcome {
    match target.try_wait_poll() {
        Ok(Some(info)) => ChildStepOutcome::Waited(info),
        Err(ref err) if is_echild_error(err) => ChildStepOutcome::LostOwnershipEchild,
        Ok(None) => {
            if kill_if_running && !sigkill_sent.swap(true, Ordering::SeqCst) {
                target.send_sigkill();
                return match target.try_wait_poll() {
                    Ok(Some(info)) => ChildStepOutcome::Waited(info),
                    Err(ref err) if is_echild_error(err) => ChildStepOutcome::LostOwnershipEchild,
                    Ok(None) => ChildStepOutcome::StillRunning,
                    Err(_) => ChildStepOutcome::TransientError,
                };
            }
            ChildStepOutcome::StillRunning
        }
        Err(_) => ChildStepOutcome::TransientError,
    }
}

struct DeferredChildEntry {
    child: Option<ChildHandle>,
    reader_thread: Option<JoinHandle<()>>,
    stderr_thread: Option<JoinHandle<()>>,
    io_lifecycle: Arc<IoThreadLifecycle>,
}

pub(crate) struct DeferredReaper {
    entries: Mutex<Vec<DeferredChildEntry>>,
    wake: Condvar,
    sweeper_ready: AtomicBool,
    start_lock: Mutex<bool>,
}

static DEFERRED_REAPER: OnceLock<DeferredReaper> = OnceLock::new();

impl DeferredReaper {
    pub(crate) fn new() -> Self {
        Self {
            entries: Mutex::new(Vec::new()),
            wake: Condvar::new(),
            sweeper_ready: AtomicBool::new(false),
            start_lock: Mutex::new(false),
        }
    }
}

fn deferred_reaper() -> &'static DeferredReaper {
    DEFERRED_REAPER.get_or_init(DeferredReaper::new)
}

/// Attempts non-blocking reaping of `entry.child` AND non-blocking `is_finished()` + `join()`
/// of `entry.reader_thread` / `entry.stderr_thread` using the unified `step_child_wait` contract.
///
/// - Sends `SIGKILL` ONLY after `try_wait` returns `Ok(None)` confirming the child is still running.
/// - Marks `ChildWaitState::Waited` strictly on `Ok(Some(_))`; marks `ChildWaitState::WaitLostEchild`
///   on `ECHILD` and clears `entry.child` (stopping signals/retries without claiming wait success)
///   while still retaining and `.join()`ing `reader_thread` and `stderr_thread`.
/// - Retains `entry.child` on `StillRunning` or `TransientError` for subsequent sweeper ticks.
fn try_reap_deferred_entry(entry: &mut DeferredChildEntry) -> bool {
    #[cfg(test)]
    if !entry.io_lifecycle.is_reaper_gate_open() {
        return false;
    }

    if let Some(ref mut child) = entry.child {
        match step_child_wait(child, &entry.io_lifecycle.sigkill_sent, true) {
            ChildStepOutcome::Waited(_) => {
                entry.child = None;
                entry
                    .io_lifecycle
                    .set_child_wait_state(ChildWaitState::Waited);
            }
            ChildStepOutcome::LostOwnershipEchild => {
                entry.child = None;
                entry
                    .io_lifecycle
                    .set_child_wait_state(ChildWaitState::WaitLostEchild);
            }
            ChildStepOutcome::StillRunning | ChildStepOutcome::TransientError => {}
        }
    }

    if entry
        .reader_thread
        .as_ref()
        .is_some_and(|h| h.is_finished())
    {
        if let Some(h) = entry.reader_thread.take() {
            let _ = h.join();
            entry
                .io_lifecycle
                .stdout_joined
                .store(true, Ordering::SeqCst);
            entry
                .io_lifecycle
                .joined_by_background_reaper
                .store(true, Ordering::SeqCst);
        }
    }

    if entry
        .stderr_thread
        .as_ref()
        .is_some_and(|h| h.is_finished())
    {
        if let Some(h) = entry.stderr_thread.take() {
            let _ = h.join();
            entry
                .io_lifecycle
                .stderr_joined
                .store(true, Ordering::SeqCst);
            entry
                .io_lifecycle
                .joined_by_background_reaper
                .store(true, Ordering::SeqCst);
        }
    }

    entry.child.is_none() && entry.reader_thread.is_none() && entry.stderr_thread.is_none()
}

impl DeferredReaper {
    fn sweep_locked(entries: &mut Vec<DeferredChildEntry>) {
        entries.retain_mut(|entry| {
            let done = try_reap_deferred_entry(entry);
            if done {
                entry
                    .io_lifecycle
                    .in_deferred_reaper
                    .store(false, Ordering::SeqCst);
            }
            !done
        });
    }

    fn run_sweeper_loop(&'static self) {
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
    }

    /// Guarantees the background sweeper thread is alive BEFORE any worker subprocess is spawned.
    /// Under extreme OS thread exhaustion where the reaper thread cannot be created, returns `Err`
    /// so `WorkerSubprocess::spawn` fails closed upfront without spawning an un-reapable child.
    #[cfg_attr(not(any(unix, test)), allow(dead_code))]
    pub(crate) fn ensure_started_with<F>(&self, spawn_fn: F) -> io::Result<()>
    where
        F: FnOnce() -> io::Result<()>,
    {
        if self.sweeper_ready.load(Ordering::Acquire) {
            return Ok(());
        }
        let mut started = self
            .start_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if *started {
            return Ok(());
        }
        spawn_fn()?;
        *started = true;
        self.sweeper_ready.store(true, Ordering::Release);
        Ok(())
    }

    #[cfg_attr(not(any(unix, test)), allow(dead_code))]
    fn ensure_started(&'static self, fail_for_test: bool) -> io::Result<()> {
        if fail_for_test {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "deferred reaper thread unavailable",
            ));
        }
        self.ensure_started_with(|| {
            thread::Builder::new()
                .name("holon-script-deferred-reaper".to_string())
                .spawn(move || self.run_sweeper_loop())
                .map(|_| ())
        })
    }

    fn hand_off(
        &'static self,
        child: Option<ChildHandle>,
        reader_thread: Option<JoinHandle<()>>,
        stderr_thread: Option<JoinHandle<()>>,
        io_lifecycle: Arc<IoThreadLifecycle>,
    ) {
        if child.is_none() && reader_thread.is_none() && stderr_thread.is_none() {
            return;
        }
        let _ = self.ensure_started(false);
        io_lifecycle
            .in_deferred_reaper
            .store(true, Ordering::SeqCst);
        let mut guard = self
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Self::sweep_locked(&mut guard);
        guard.push(DeferredChildEntry {
            child,
            reader_thread,
            stderr_thread,
            io_lifecycle,
        });
        self.wake.notify_all();
    }

    #[cfg_attr(not(unix), allow(dead_code))]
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
/// the number of children still awaiting kernel exit or I/O thread join confirmation.
#[cfg_attr(not(unix), allow(dead_code))]
pub(crate) fn sweep_deferred_reaper() -> usize {
    deferred_reaper().sweep_once()
}

/// Releases a test reaper hold gate and notifies the background `DeferredReaper` thread
/// WITHOUT driving a manual sweep on the caller thread.
#[cfg(test)]
pub(crate) fn release_reaper_hold_gate_for_test(gate: &AtomicBool) {
    gate.store(true, Ordering::SeqCst);
    deferred_reaper().wake.notify_all();
}

/// Controlled transport errors (only numeric/enum fields; zero raw payloads or stderr text).
///
/// Platform & resource boundary contract:
/// - **Linux (`target_os = "linux"`)**: full runtime support (`O_NONBLOCK` + `poll(POLLOUT)`
///   bounded pipe writes; provably complete FD `CLOEXEC` isolation via
///   `close_range(3, u32::MAX, CLOSE_RANGE_CLOEXEC)` or `/proc/self/fd` `SYS_getdents64`;
///   `PR_SET_PDEATHSIG`).
/// - **Non-Linux Unix (`macOS` / `BSD`)**: fails closed with `SpawnFailed` (`ENOSYS` in `pre_exec`)
///   because neither `CLOSE_RANGE_CLOEXEC` nor Linux `/proc/self/fd` `SYS_getdents64` is available
///   to prove complete open-FD table isolation without relying on `RLIMIT_NOFILE` heuristics.
/// - **Non-Unix (`Windows`, etc.)**: fails closed with `BoundedIoUnsupported`.
/// - **Extreme thread/resource exhaustion**: `WorkerSubprocess::spawn` verifies the background
///   `DeferredReaper` sweeper thread is running before `Command::spawn()`; if either the background
///   reaper thread or post-spawn pipe/I/O setup cannot be created, `spawn` fails closed with
///   `SpawnFailed` rather than running an un-reapable child.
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
    child: Option<ChildHandle>,
    stdin_pipe: Option<ChildStdin>,
    frame_rx: Option<Receiver<Result<WorkerToHostFrame, ProtocolError>>>,
    reader_thread: Option<JoinHandle<()>>,
    stderr_thread: Option<JoinHandle<()>>,
    io_lifecycle: Arc<IoThreadLifecycle>,
    reap_status: ReapStatus,
    reap_sync_timeout: Duration,
    join_sync_timeout: Duration,
    #[cfg(test)]
    force_defer_sync_reap: bool,
    step_frame_max_bytes: usize,
    bootstrap_frame_max_bytes: usize,
}

impl WorkerSubprocess {
    pub fn spawn(
        executable: &WorkerExecutable,
        limits: &ScriptLimits,
    ) -> Result<Self, WorkerTransportError> {
        Self::spawn_with_test_config(executable, limits, SpawnTestConfig::default())
    }

    #[cfg(all(test, unix))]
    pub(crate) fn spawn_with_fd_options(
        executable: &WorkerExecutable,
        limits: &ScriptLimits,
        fd_options: FdIsolationOptions,
    ) -> Result<Self, WorkerTransportError> {
        Self::spawn_with_test_config(
            executable,
            limits,
            SpawnTestConfig {
                fd_options,
                ..SpawnTestConfig::default()
            },
        )
    }

    #[cfg(not(unix))]
    pub(crate) fn spawn_with_test_config(
        _executable: &WorkerExecutable,
        _limits: &ScriptLimits,
        _test_cfg: SpawnTestConfig,
    ) -> Result<Self, WorkerTransportError> {
        // Fail closed on non-Unix targets where non-blocking bounded pipe writes and full
        // inherited-FD `CLOEXEC` isolation are not supported.
        Err(WorkerTransportError::BoundedIoUnsupported)
    }

    #[cfg(unix)]
    pub(crate) fn spawn_with_test_config(
        executable: &WorkerExecutable,
        limits: &ScriptLimits,
        test_cfg: SpawnTestConfig,
    ) -> Result<Self, WorkerTransportError> {
        #[cfg(test)]
        let fail_reaper_start = test_cfg.fail_reaper_start;
        #[cfg(not(test))]
        let fail_reaper_start = false;

        // Guarantee background reaper custodianship BEFORE spawning any OS child process.
        deferred_reaper()
            .ensure_started(fail_reaper_start)
            .map_err(|e| WorkerTransportError::SpawnFailed { kind: e.kind() })?;
        let _ = sweep_deferred_reaper();

        let fd_options = test_cfg.fd_options;
        let reap_sync_timeout = test_cfg
            .reap_sync_timeout
            .unwrap_or(DEFAULT_SYNC_REAP_TIMEOUT);
        let join_sync_timeout = test_cfg
            .join_sync_timeout
            .unwrap_or(DEFAULT_SYNC_JOIN_TIMEOUT);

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
                #[cfg(all(test, unix))]
                if let Some(low_limit) = fd_options.lower_rlimit_nofile_in_child {
                    let lim = libc::rlimit {
                        rlim_cur: low_limit as libc::rlim_t,
                        rlim_max: low_limit as libc::rlim_t,
                    };
                    if libc::setrlimit(libc::RLIMIT_NOFILE, &lim) != 0 {
                        return Err(io::Error::last_os_error());
                    }
                }
                ensure_extra_fds_cloexec_os(fd_options)?;
                Ok(())
            });
        }

        #[cfg(test)]
        let io_lifecycle = Arc::new(IoThreadLifecycle::with_test_gates(
            test_cfg.io_exit_gate,
            test_cfg.reaper_hold_gate,
        ));
        #[cfg(not(test))]
        let io_lifecycle = Arc::new(IoThreadLifecycle::default());

        let child = cmd
            .spawn()
            .map_err(|e| WorkerTransportError::SpawnFailed { kind: e.kind() })?;
        let pid = child.id();
        #[cfg(test)]
        if let Some(ref pid_slot) = test_cfg.spawned_pid_out {
            pid_slot.store(pid, Ordering::SeqCst);
        }

        // Immediately wrap `child` in custodian `Self` BEFORE any pipe setup or thread creation
        // so initialization failures or unwinding can never leak an unmanaged `Child` or block in `wait()`.
        let mut custodian = Self {
            pid,
            child: Some(ChildHandle::Real { pid, child }),
            stdin_pipe: None,
            frame_rx: None,
            reader_thread: None,
            stderr_thread: None,
            io_lifecycle,
            reap_status: ReapStatus::Running,
            reap_sync_timeout,
            join_sync_timeout,
            #[cfg(test)]
            force_defer_sync_reap: test_cfg.force_defer_sync_reap,
            step_frame_max_bytes: limits.step_frame_max_bytes(),
            bootstrap_frame_max_bytes: limits.bootstrap_frame_max_bytes(),
        };

        if let Err(err) = custodian.init_pipes_and_threads(test_cfg.fault) {
            let kind = err.kind();
            let _ = custodian.kill_and_reap();
            return Err(WorkerTransportError::SpawnFailed { kind });
        }

        Ok(custodian)
    }

    /// Constructs a `WorkerSubprocess` backed by a controllable `ChildWaitTarget` and two real
    /// joinable I/O threads (without spawning or signaling any OS process) so `ECHILD` and
    /// transient `try_wait` errors can be verified end-to-end across synchronous and background
    /// `DeferredReaper` paths.
    #[cfg(test)]
    pub(crate) fn from_injected_child_for_test(
        target: Box<dyn ChildWaitTarget + Send>,
        reap_sync_timeout: Duration,
        join_sync_timeout: Duration,
        io_exit_gate: Option<Arc<(Mutex<bool>, Condvar)>>,
        reaper_hold_gate: Option<Arc<AtomicBool>>,
    ) -> io::Result<Self> {
        deferred_reaper().ensure_started(false)?;
        let io_lifecycle = Arc::new(IoThreadLifecycle::with_test_gates(
            io_exit_gate,
            reaper_hold_gate,
        ));
        let limits = ScriptLimits::default();

        io_lifecycle.stdout_spawned.store(true, Ordering::SeqCst);
        let out_lc = Arc::clone(&io_lifecycle);
        let reader_thread = thread::Builder::new()
            .name("holon-script-stdout-test".to_string())
            .spawn(move || {
                let _guard = IoThreadExitGuard {
                    lifecycle: out_lc,
                    is_stdout: true,
                };
            })?;

        io_lifecycle.stderr_spawned.store(true, Ordering::SeqCst);
        let err_lc = Arc::clone(&io_lifecycle);
        let stderr_thread = thread::Builder::new()
            .name("holon-script-stderr-test".to_string())
            .spawn(move || {
                let _guard = IoThreadExitGuard {
                    lifecycle: err_lc,
                    is_stdout: false,
                };
            })?;

        Ok(Self {
            pid: 0,
            child: Some(ChildHandle::Injected(target)),
            stdin_pipe: None,
            frame_rx: None,
            reader_thread: Some(reader_thread),
            stderr_thread: Some(stderr_thread),
            io_lifecycle,
            reap_status: ReapStatus::Running,
            reap_sync_timeout,
            join_sync_timeout,
            force_defer_sync_reap: false,
            step_frame_max_bytes: limits.step_frame_max_bytes(),
            bootstrap_frame_max_bytes: limits.bootstrap_frame_max_bytes(),
        })
    }

    #[cfg(unix)]
    fn init_pipes_and_threads(&mut self, fault: PostSpawnFault) -> io::Result<()> {
        let _ = fault;
        let child = self
            .child
            .as_mut()
            .and_then(|c| c.stdio_child_mut())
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

        let stdout_lifecycle = Arc::clone(&self.io_lifecycle);
        self.io_lifecycle
            .stdout_spawned
            .store(true, Ordering::SeqCst);
        let reader_thread = match thread::Builder::new()
            .name("holon-script-stdout".to_string())
            .spawn(move || {
                let _exit_guard = IoThreadExitGuard {
                    lifecycle: stdout_lifecycle,
                    is_stdout: true,
                };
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
            }) {
            Ok(h) => h,
            Err(e) => {
                self.io_lifecycle
                    .stdout_spawned
                    .store(false, Ordering::SeqCst);
                return Err(e);
            }
        };
        self.frame_rx = Some(rx);
        self.reader_thread = Some(reader_thread);

        #[cfg(test)]
        if fault == PostSpawnFault::FailStderrThreadSpawn {
            return Err(io::Error::from_raw_os_error(libc::EAGAIN));
        }

        let stderr_lifecycle = Arc::clone(&self.io_lifecycle);
        self.io_lifecycle
            .stderr_spawned
            .store(true, Ordering::SeqCst);
        let stderr_thread = match thread::Builder::new()
            .name("holon-script-stderr".to_string())
            .spawn(move || {
                let _exit_guard = IoThreadExitGuard {
                    lifecycle: stderr_lifecycle,
                    is_stdout: false,
                };
                let _ = io::copy(&mut stderr, &mut io::sink());
            }) {
            Ok(h) => h,
            Err(e) => {
                self.io_lifecycle
                    .stderr_spawned
                    .store(false, Ordering::SeqCst);
                return Err(e);
            }
        };
        self.stderr_thread = Some(stderr_thread);

        Ok(())
    }

    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// Returns `true` strictly after `wait` / `try_wait` has confirmed OS reaping (`Ok(Some(_))`)
    /// of the child PID (`ECHILD` lost-ownership never sets this to `true`).
    pub fn is_reaped(&self) -> bool {
        self.io_lifecycle.is_child_waited()
    }

    #[allow(dead_code)]
    pub(crate) fn reap_status(&self) -> ReapStatus {
        self.reap_status
    }

    #[cfg(test)]
    pub(crate) fn io_threads_joined(&self) -> bool {
        self.io_lifecycle.all_joined()
            && self.reader_thread.is_none()
            && self.stderr_thread.is_none()
    }

    #[cfg(test)]
    pub(crate) fn io_lifecycle_for_test(&self) -> Arc<IoThreadLifecycle> {
        Arc::clone(&self.io_lifecycle)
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

    /// Sends a frame over non-blocking `stdin` against a shared absolute `deadline`, covering
    /// wire encoding + writes and re-checking `Instant::now() >= deadline` before returning `Ok(())`.
    pub(crate) fn send_frame_until_deadline(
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
    pub(crate) fn recv_frame_until_deadline(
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
    pub(crate) fn graceful_shutdown_or_kill(&mut self) -> ReapStatus {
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
                loop {
                    match step_child_wait(child, &self.io_lifecycle.sigkill_sent, false) {
                        ChildStepOutcome::Waited(_) => {
                            self.io_lifecycle
                                .set_child_wait_state(ChildWaitState::Waited);
                            self.child.take();
                            self.frame_rx.take();
                            return self.finish_child_terminal_and_io_threads();
                        }
                        ChildStepOutcome::LostOwnershipEchild => {
                            self.io_lifecycle
                                .set_child_wait_state(ChildWaitState::WaitLostEchild);
                            self.child.take();
                            self.frame_rx.take();
                            return self.finish_child_terminal_and_io_threads();
                        }
                        ChildStepOutcome::StillRunning | ChildStepOutcome::TransientError => {
                            if Instant::now() >= grace_deadline {
                                break;
                            }
                            thread::sleep(Duration::from_millis(1));
                        }
                    }
                }
            }
        }
        self.kill_and_reap_status()
    }

    /// Joins finished I/O threads within `self.join_sync_timeout` once the child wait state has
    /// reached a terminal outcome (`Waited` or `WaitLostEchild`). If any I/O thread has not yet
    /// terminated (e.g., delayed pipe EOF), transfers sole `JoinHandle` ownership to `DeferredReaper`
    /// rather than dropping/detaching unfinished threads.
    fn finish_child_terminal_and_io_threads(&mut self) -> ReapStatus {
        let join_deadline = Instant::now() + self.join_sync_timeout;
        loop {
            let r_done = self.reader_thread.as_ref().is_none_or(|h| h.is_finished());
            let e_done = self.stderr_thread.as_ref().is_none_or(|h| h.is_finished());
            if r_done && e_done {
                break;
            }
            if Instant::now() >= join_deadline {
                break;
            }
            thread::sleep(Duration::from_millis(1));
        }

        if self.reader_thread.as_ref().is_some_and(|h| h.is_finished()) {
            if let Some(handle) = self.reader_thread.take() {
                let _ = handle.join();
                self.io_lifecycle
                    .stdout_joined
                    .store(true, Ordering::SeqCst);
            }
        }
        if self.stderr_thread.as_ref().is_some_and(|h| h.is_finished()) {
            if let Some(handle) = self.stderr_thread.take() {
                let _ = handle.join();
                self.io_lifecycle
                    .stderr_joined
                    .store(true, Ordering::SeqCst);
            }
        }

        if self.reader_thread.is_none()
            && self.stderr_thread.is_none()
            && self.io_lifecycle.all_joined()
        {
            let status = if self.io_lifecycle.is_child_waited() {
                ReapStatus::Reaped
            } else {
                ReapStatus::WaitLost
            };
            self.reap_status = status;
            status
        } else {
            self.reap_status = ReapStatus::DeferredToReaper;
            deferred_reaper().hand_off(
                None,
                self.reader_thread.take(),
                self.stderr_thread.take(),
                Arc::clone(&self.io_lifecycle),
            );
            ReapStatus::DeferredToReaper
        }
    }

    /// Terminates the child (only sending `SIGKILL` after confirming `try_wait` is `Ok(None)`),
    /// disconnects the bounded `stdout` channel BEFORE joining reader threads, and returns `true`
    /// (`ReapStatus::Reaped`) strictly when `try_wait()` confirms OS reaping (`Ok(Some(_))`) AND
    /// all I/O threads are joined (`ECHILD` returns `false` / `ReapStatus::WaitLost`, while still
    /// joining I/O threads; unresolved waits or threads transfer to `DeferredReaper`).
    pub fn kill_and_reap(&mut self) -> bool {
        self.kill_and_reap_status() == ReapStatus::Reaped
    }

    pub(crate) fn kill_and_reap_status(&mut self) -> ReapStatus {
        self.stdin_pipe.take();
        self.frame_rx.take();

        if self.reap_status != ReapStatus::Running {
            return self.reap_status;
        }

        let Some(mut child) = self.child.take() else {
            return self.finish_child_terminal_and_io_threads();
        };

        #[cfg(test)]
        let skip_sync = self.force_defer_sync_reap;
        #[cfg(not(test))]
        let skip_sync = false;

        if !skip_sync {
            let deadline = Instant::now() + self.reap_sync_timeout;
            loop {
                match step_child_wait(&mut child, &self.io_lifecycle.sigkill_sent, true) {
                    ChildStepOutcome::Waited(_) => {
                        self.io_lifecycle
                            .set_child_wait_state(ChildWaitState::Waited);
                        return self.finish_child_terminal_and_io_threads();
                    }
                    ChildStepOutcome::LostOwnershipEchild => {
                        self.io_lifecycle
                            .set_child_wait_state(ChildWaitState::WaitLostEchild);
                        return self.finish_child_terminal_and_io_threads();
                    }
                    ChildStepOutcome::StillRunning | ChildStepOutcome::TransientError => {
                        if Instant::now() >= deadline {
                            break;
                        }
                        thread::sleep(Duration::from_millis(1));
                    }
                }
            }
        }

        self.reap_status = ReapStatus::DeferredToReaper;
        deferred_reaper().hand_off(
            Some(child),
            self.reader_thread.take(),
            self.stderr_thread.take(),
            Arc::clone(&self.io_lifecycle),
        );
        ReapStatus::DeferredToReaper
    }

    /// Polls `try_wait()` for up to `grace` after early pipe disconnect; if the child is still
    /// running after closing stdout, forcibly `SIGKILL`s & reaps it as `EarlyStdoutEof`.
    #[cfg_attr(not(unix), allow(dead_code))]
    fn harvest_crash_or_kill(&mut self, grace: Duration) -> WorkerTransportError {
        self.stdin_pipe.take();
        let deadline = Instant::now() + grace;

        if let Some(ref mut child) = self.child {
            loop {
                match step_child_wait(child, &self.io_lifecycle.sigkill_sent, false) {
                    ChildStepOutcome::Waited(info) => {
                        self.io_lifecycle
                            .set_child_wait_state(ChildWaitState::Waited);
                        self.child.take();
                        self.frame_rx.take();
                        let _ = self.finish_child_terminal_and_io_threads();
                        return WorkerTransportError::WorkerCrashed {
                            exit_code: info.exit_code,
                            signal: info.signal,
                        };
                    }
                    ChildStepOutcome::LostOwnershipEchild => {
                        self.io_lifecycle
                            .set_child_wait_state(ChildWaitState::WaitLostEchild);
                        self.child.take();
                        self.frame_rx.take();
                        let _ = self.finish_child_terminal_and_io_threads();
                        return WorkerTransportError::EarlyStdoutEof;
                    }
                    ChildStepOutcome::StillRunning | ChildStepOutcome::TransientError => {
                        if Instant::now() >= deadline {
                            break;
                        }
                        thread::sleep(Duration::from_millis(1));
                    }
                }
            }
        }

        // Child closed stdout/stdin without confirmed exit -> bounded kill & reap!
        let _ = self.kill_and_reap();
        WorkerTransportError::EarlyStdoutEof
    }
}

impl Drop for WorkerSubprocess {
    fn drop(&mut self) {
        let _ = self.kill_and_reap();
    }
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
    /// caller must fall back to `/proc/self/fd` enumeration.
    fn try_close_range_cloexec(&mut self) -> io::Result<bool>;

    /// Enumerates every currently open FD `>= 3` from the kernel's actual open-file table
    /// (via Linux `/proc/self/fd` `SYS_getdents64` using a stack buffer) and invokes `visit(fd)`.
    /// Returns `Ok(true)` if full enumeration completed, `Ok(false)` if `/proc/self/fd` is not
    /// mounted/supported on this target, or `Err(e)` on any `visit(fd)` or read error.
    fn try_enumerate_open_fds(
        &mut self,
        visit: &mut dyn FnMut(&mut Self, libc::c_int) -> io::Result<()>,
    ) -> io::Result<bool>;

    fn fcntl_getfd(&mut self, fd: libc::c_int) -> io::Result<libc::c_int>;

    fn fcntl_setfd(&mut self, fd: libc::c_int, flags: libc::c_int) -> io::Result<()>;
}

#[cfg(unix)]
fn mark_single_fd_cloexec<O: FdSyscallOps>(ops: &mut O, fd: libc::c_int) -> io::Result<()> {
    let flags = ops.fcntl_getfd(fd)?;
    if (flags & libc::FD_CLOEXEC) == 0 {
        ops.fcntl_setfd(fd, flags | libc::FD_CLOEXEC)?;
    }
    Ok(())
}

/// Provably complete, fail-closed FD `CLOEXEC` isolation for all inherited descriptors `>= 3`.
///
/// - Never guesses an upper FD bound from `RLIMIT_NOFILE` / `_SC_OPEN_MAX` (because high FDs
///   opened prior to a `setrlimit` reduction remain open above `rlim_cur`/`rlim_max`).
/// - Never swallows `fcntl(F_GETFD / F_SETFD)` errors.
/// - Refuses to start (`Err(ENOSYS)`) whenever neither `close_range(..., CLOSE_RANGE_CLOEXEC)`
///   nor `/proc/self/fd` (`SYS_getdents64`) can prove complete open-table coverage.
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
                    if let Err(e) = mark_single_fd_cloexec(ops_inner, fd) {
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

    Err(io::Error::from_raw_os_error(libc::ENOSYS))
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
