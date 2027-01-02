use crate::limits::ScriptLimits;
use crate::protocol::{
    encode_bounded_frame, read_bounded_frame, HostToWorkerFrame, ProtocolError, WorkerToHostFrame,
};
use crate::worker::INTERNAL_WORKER_SUBCOMMAND;
use std::fs;
use std::io::{self, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

#[cfg(unix)]
use std::os::unix::io::AsRawFd;
#[cfg(unix)]
use std::os::unix::process::CommandExt;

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

/// Controlled transport errors (only numeric/enum fields; zero raw payloads or stderr text).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkerTransportError {
    SpawnFailed {
        kind: io::ErrorKind,
    },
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
/// All send, receive, early-EOF, and shutdown paths are strictly bounded by deadlines
/// and end with forcible `SIGKILL` + bounded reaping.
pub struct WorkerSubprocess {
    pid: u32,
    child: Child,
    stdin_pipe: Option<ChildStdin>,
    frame_rx: Receiver<Result<WorkerToHostFrame, ProtocolError>>,
    reader_thread: Option<JoinHandle<()>>,
    stderr_thread: Option<JoinHandle<()>>,
    reaped: bool,
    step_frame_max_bytes: usize,
    bootstrap_frame_max_bytes: usize,
}

impl WorkerSubprocess {
    pub fn spawn(
        executable: &WorkerExecutable,
        limits: &ScriptLimits,
    ) -> Result<Self, WorkerTransportError> {
        let mut cmd = Command::new(&executable.program);
        cmd.args(&executable.args)
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        #[cfg(unix)]
        {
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
                    mark_extra_fds_cloexec();
                    Ok(())
                });
            }
        }

        let mut child = cmd
            .spawn()
            .map_err(|e| WorkerTransportError::SpawnFailed { kind: e.kind() })?;
        let pid = child.id();

        let stdin = child
            .stdin
            .take()
            .ok_or(WorkerTransportError::SpawnFailed {
                kind: io::ErrorKind::BrokenPipe,
            })?;
        let stdout = child
            .stdout
            .take()
            .ok_or(WorkerTransportError::SpawnFailed {
                kind: io::ErrorKind::BrokenPipe,
            })?;
        let mut stderr = child
            .stderr
            .take()
            .ok_or(WorkerTransportError::SpawnFailed {
                kind: io::ErrorKind::BrokenPipe,
            })?;

        #[cfg(unix)]
        set_fd_nonblocking(stdin.as_raw_fd()).map_err(|e| {
            let _ = child.kill();
            let _ = child.wait();
            WorkerTransportError::SpawnFailed { kind: e.kind() }
        })?;

        let step_frame_max_bytes = limits.step_frame_max_bytes();
        let bootstrap_frame_max_bytes = limits.bootstrap_frame_max_bytes();

        // Bounded queue of capacity 2 prevents unbounded memory accumulation from chatty workers.
        let (tx, rx) = mpsc::sync_channel::<Result<WorkerToHostFrame, ProtocolError>>(2);

        let reader_thread = thread::spawn(move || {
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
        });

        // Drain stderr into sink so child stderr pipe never blocks, while retaining
        // zero untrusted diagnostic bytes in host memory.
        let stderr_thread = thread::spawn(move || {
            let _ = io::copy(&mut stderr, &mut io::sink());
        });

        Ok(Self {
            pid,
            child,
            stdin_pipe: Some(stdin),
            frame_rx: rx,
            reader_thread: Some(reader_thread),
            stderr_thread: Some(stderr_thread),
            reaped: false,
            step_frame_max_bytes,
            bootstrap_frame_max_bytes,
        })
    }

    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// Sends a frame over non-blocking `stdin` bounded strictly by `timeout` and `cancel`.
    /// If the worker refuses to read large frames (> OS pipe capacity), kills & reaps on deadline.
    pub fn send_frame_with_watchdog(
        &mut self,
        frame: &HostToWorkerFrame,
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> Result<(), WorkerTransportError> {
        let max_bytes = match frame {
            HostToWorkerFrame::StartTurn { .. } | HostToWorkerFrame::ValidateCandidate { .. } => {
                self.bootstrap_frame_max_bytes
            }
            _ => self.step_frame_max_bytes,
        };

        let wire = encode_bounded_frame(frame, max_bytes).map_err(|err| {
            self.kill_and_reap();
            WorkerTransportError::Protocol(err)
        })?;

        self.write_raw_bounded(&wire, timeout, cancel)
    }

    fn write_raw_bounded(
        &mut self,
        wire: &[u8],
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> Result<(), WorkerTransportError> {
        let deadline = Instant::now() + timeout;
        let mut written = 0usize;

        while written < wire.len() {
            if cancel.is_cancelled() {
                self.kill_and_reap();
                return Err(WorkerTransportError::Cancelled);
            }
            let now = Instant::now();
            if now >= deadline {
                self.kill_and_reap();
                return Err(WorkerTransportError::StepWatchdogTimeout {
                    timeout_ms: timeout.as_millis() as u64,
                });
            }

            let Some(ref mut stdin) = self.stdin_pipe else {
                self.kill_and_reap();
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
                    let slice = (deadline - Instant::now()).min(Duration::from_millis(4));
                    #[cfg(unix)]
                    poll_fd_writable(stdin.as_raw_fd(), slice);
                    #[cfg(not(unix))]
                    thread::sleep(slice);
                }
                Err(e) if e.kind() == io::ErrorKind::BrokenPipe => {
                    let err = self.harvest_crash_or_kill(Duration::from_millis(20));
                    return Err(err);
                }
                Err(e) => {
                    let kind = e.kind();
                    self.kill_and_reap();
                    return Err(WorkerTransportError::Protocol(ProtocolError::Io { kind }));
                }
            }
        }
        Ok(())
    }

    /// Receives a frame from `stdout` bounded strictly by `timeout` and `cancel`.
    /// If `stdout` closes early while the worker process stays alive, kills & reaps within <= 25ms.
    pub fn recv_frame_with_watchdog(
        &mut self,
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> Result<WorkerToHostFrame, WorkerTransportError> {
        let deadline = Instant::now() + timeout;
        let poll_quantum = Duration::from_millis(4);

        loop {
            if cancel.is_cancelled() {
                self.kill_and_reap();
                return Err(WorkerTransportError::Cancelled);
            }

            let now = Instant::now();
            if now >= deadline {
                self.kill_and_reap();
                return Err(WorkerTransportError::StepWatchdogTimeout {
                    timeout_ms: timeout.as_millis() as u64,
                });
            }

            let wait_slice = (deadline - now).min(poll_quantum);
            match self.frame_rx.recv_timeout(wait_slice) {
                Ok(Ok(frame)) => return Ok(frame),
                Ok(Err(proto_err)) => {
                    self.kill_and_reap();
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
    pub fn graceful_shutdown_or_kill(&mut self) {
        if !self.reaped {
            if let Ok(wire) =
                encode_bounded_frame(&HostToWorkerFrame::Shutdown, self.step_frame_max_bytes)
            {
                let no_cancel = CancellationToken::new();
                let _ = self.write_raw_bounded(&wire, Duration::from_millis(15), &no_cancel);
            }
            self.stdin_pipe.take();
            let grace_deadline = Instant::now() + Duration::from_millis(20);
            while Instant::now() < grace_deadline {
                if let Ok(Some(_)) = self.child.try_wait() {
                    self.reaped = true;
                    break;
                }
                thread::sleep(Duration::from_millis(1));
            }
        }
        self.kill_and_reap();
    }

    /// Forcibly terminates the child (and its process group) via `SIGKILL` and reaps it with a bounded wait loop.
    pub fn kill_and_reap(&mut self) {
        self.stdin_pipe.take();
        if !self.reaped {
            if let Ok(Some(_)) = self.child.try_wait() {
                self.reaped = true;
            } else {
                #[cfg(unix)]
                if self.pid > 1 {
                    unsafe {
                        let _ = libc::kill(-(self.pid as i32), libc::SIGKILL);
                    }
                }
                let _ = self.child.kill();
                let reap_deadline = Instant::now() + Duration::from_millis(500);
                while Instant::now() < reap_deadline {
                    if let Ok(Some(_)) = self.child.try_wait() {
                        self.reaped = true;
                        break;
                    }
                    thread::sleep(Duration::from_millis(1));
                }
                if !self.reaped {
                    if let Ok(Some(_)) = self.child.try_wait() {
                        self.reaped = true;
                    }
                }
            }
        }
        if self.reaped {
            let join_deadline = Instant::now() + Duration::from_millis(25);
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
    }

    /// Polls `try_wait()` for up to `grace` after early pipe disconnect; if the child is still
    /// running after closing stdout, forcibly `SIGKILL`s & reaps it as `EarlyStdoutEof`.
    fn harvest_crash_or_kill(&mut self, grace: Duration) -> WorkerTransportError {
        self.stdin_pipe.take();
        let deadline = Instant::now() + grace;
        let mut observed_status: Option<ExitStatus> = None;

        loop {
            match self.child.try_wait() {
                Ok(Some(st)) => {
                    self.reaped = true;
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

        if let Some(st) = observed_status {
            self.kill_and_reap();
            return WorkerTransportError::WorkerCrashed {
                exit_code: st.code(),
                signal: status_signal(&st),
            };
        }

        // Child closed stdout/stdin without exiting -> kill & reap immediately!
        self.kill_and_reap();
        WorkerTransportError::EarlyStdoutEof
    }
}

impl Drop for WorkerSubprocess {
    fn drop(&mut self) {
        self.kill_and_reap();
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

/// Ensures every inherited file descriptor `>= 3` has `FD_CLOEXEC` set before `execve`.
#[cfg(unix)]
unsafe fn mark_extra_fds_cloexec() {
    #[cfg(target_os = "linux")]
    {
        const CLOSE_RANGE_CLOEXEC: libc::c_uint = 1 << 2;
        let rc = libc::syscall(
            libc::SYS_close_range,
            3 as libc::c_uint,
            libc::c_uint::MAX,
            CLOSE_RANGE_CLOEXEC,
        );
        if rc == 0 {
            return;
        }
    }

    let max_fd = libc::sysconf(libc::_SC_OPEN_MAX);
    let upper = if max_fd > 3 && max_fd <= 65_536 {
        max_fd as libc::c_int
    } else {
        1024
    };
    for fd in 3..upper {
        let flags = libc::fcntl(fd, libc::F_GETFD);
        if flags >= 0 && (flags & libc::FD_CLOEXEC) == 0 {
            let _ = libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC);
        }
    }
}
