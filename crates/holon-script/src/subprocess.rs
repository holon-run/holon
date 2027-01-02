use crate::limits::ScriptLimits;
use crate::protocol::{
    read_bounded_frame, write_bounded_frame, HostToWorkerFrame, ProtocolError, WorkerToHostFrame,
};
use crate::worker::INTERNAL_WORKER_SUBCOMMAND;
use std::fs;
use std::io::{BufReader, BufWriter, Read};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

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

    /// Resolves the current running `holon` executable (`std::env::current_exe()`), falling
    /// back to a sibling `holon-script-worker` or `holon` binary when invoked from a Cargo test runner.
    pub fn detect_default() -> Result<Self, String> {
        if let Ok(explicit) = std::env::var("HOLON_SCRIPT_WORKER_BIN") {
            let p = PathBuf::from(explicit);
            if p.exists() {
                return Ok(Self::holon_subcommand(p));
            }
        }
        let exe =
            std::env::current_exe().map_err(|e| format!("failed to resolve current_exe: {}", e))?;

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
        if rc == -1 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH) {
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkerTransportError {
    SpawnFailed(String),
    Cancelled,
    StepWatchdogTimeout { timeout_ms: u64 },
    Protocol(ProtocolError),
    WorkerCrashed { exit_summary: String },
}

/// Dedicated single-turn QuickJS worker child process owned by the parent host.
///
/// Clears inherited environment variables, marks non-stdio file descriptors `FD_CLOEXEC`,
/// arms `PR_SET_PDEATHSIG(SIGKILL)` on Linux, and guarantees forcible `SIGKILL` + `wait()`
/// cleanup on drop.
pub struct WorkerSubprocess {
    pid: u32,
    child: Child,
    stdin_writer: Option<BufWriter<ChildStdin>>,
    frame_rx: Receiver<Result<WorkerToHostFrame, ProtocolError>>,
    reader_thread: Option<JoinHandle<()>>,
    stderr_thread: Option<JoinHandle<String>>,
    reaped: bool,
    max_frame_bytes: usize,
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
            let parent_pid = unsafe { libc::getpid() };
            unsafe {
                cmd.pre_exec(move || {
                    #[cfg(target_os = "linux")]
                    {
                        if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 {
                            return Err(std::io::Error::last_os_error());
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
            .map_err(|e| WorkerTransportError::SpawnFailed(e.to_string()))?;
        let pid = child.id();

        let stdin = child.stdin.take().ok_or_else(|| {
            WorkerTransportError::SpawnFailed("missing child stdin pipe".to_string())
        })?;
        let stdout = child.stdout.take().ok_or_else(|| {
            WorkerTransportError::SpawnFailed("missing child stdout pipe".to_string())
        })?;
        let mut stderr = child.stderr.take().ok_or_else(|| {
            WorkerTransportError::SpawnFailed("missing child stderr pipe".to_string())
        })?;

        let max_frame_bytes = limits.max_frame_bytes;
        let (tx, rx) = mpsc::sync_channel::<Result<WorkerToHostFrame, ProtocolError>>(2);

        let reader_thread = thread::spawn(move || {
            let mut buf_reader = BufReader::new(stdout);
            loop {
                let res =
                    read_bounded_frame::<_, WorkerToHostFrame>(&mut buf_reader, max_frame_bytes);
                let is_terminal_err = res.is_err();
                if matches!(res, Err(ProtocolError::UnexpectedEof)) {
                    break;
                }
                if tx.send(res).is_err() || is_terminal_err {
                    break;
                }
            }
        });

        let stderr_thread = thread::spawn(move || {
            let mut buf = Vec::with_capacity(512);
            let _ = (&mut stderr).take(4096).read_to_end(&mut buf);
            String::from_utf8_lossy(&buf).trim().to_string()
        });

        Ok(Self {
            pid,
            child,
            stdin_writer: Some(BufWriter::new(stdin)),
            frame_rx: rx,
            reader_thread: Some(reader_thread),
            stderr_thread: Some(stderr_thread),
            reaped: false,
            max_frame_bytes,
        })
    }

    pub fn pid(&self) -> u32 {
        self.pid
    }

    pub fn send_frame(&mut self, frame: &HostToWorkerFrame) -> Result<(), WorkerTransportError> {
        let Some(ref mut writer) = self.stdin_writer else {
            return Err(WorkerTransportError::WorkerCrashed {
                exit_summary: "worker stdin already closed".to_string(),
            });
        };
        write_bounded_frame(writer, frame, self.max_frame_bytes).map_err(|err| {
            self.kill_and_reap();
            WorkerTransportError::Protocol(err)
        })?;
        Ok(())
    }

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
                    let status = self.wait_reap();
                    let summary = format_exit_status(status.as_ref());
                    return Err(WorkerTransportError::WorkerCrashed {
                        exit_summary: summary,
                    });
                }
            }
        }
    }

    pub fn graceful_shutdown_or_kill(&mut self) {
        if !self.reaped {
            if let Some(mut writer) = self.stdin_writer.take() {
                let _ = write_bounded_frame(
                    &mut writer,
                    &HostToWorkerFrame::Shutdown,
                    self.max_frame_bytes,
                );
            }
            let grace_deadline = Instant::now() + Duration::from_millis(30);
            while Instant::now() < grace_deadline {
                if let Ok(Some(_)) = self.child.try_wait() {
                    self.reaped = true;
                    break;
                }
                thread::sleep(Duration::from_millis(1));
            }
            self.kill_and_reap();
        }
    }

    pub fn kill_and_reap(&mut self) {
        self.stdin_writer.take();
        if !self.reaped {
            let _ = self.child.kill();
            let _ = self.child.wait();
            self.reaped = true;
        }
        if let Some(handle) = self.reader_thread.take() {
            let _ = handle.join();
        }
        if let Some(handle) = self.stderr_thread.take() {
            let _ = handle.join();
        }
    }

    fn wait_reap(&mut self) -> Option<ExitStatus> {
        self.stdin_writer.take();
        let status = if !self.reaped {
            let st = self.child.wait().ok();
            self.reaped = true;
            st
        } else {
            self.child.try_wait().ok().flatten()
        };
        if let Some(handle) = self.reader_thread.take() {
            let _ = handle.join();
        }
        if let Some(handle) = self.stderr_thread.take() {
            let _ = handle.join();
        }
        status
    }
}

impl Drop for WorkerSubprocess {
    fn drop(&mut self) {
        self.kill_and_reap();
    }
}

fn format_exit_status(status: Option<&ExitStatus>) -> String {
    match status {
        Some(st) => {
            #[cfg(unix)]
            {
                use std::os::unix::process::ExitStatusExt;
                if let Some(sig) = st.signal() {
                    return format!("terminated by signal {}", sig);
                }
            }
            match st.code() {
                Some(code) => format!("exited with status {}", code),
                None => "terminated without exit code".to_string(),
            }
        }
        None => "exit status unavailable".to_string(),
    }
}

/// Ensures every inherited file descriptor `>= 3` has `FD_CLOEXEC` set before `execve`,
/// leaving Rust's internal `CLOEXEC` error pipe intact while guaranteeing no non-stdio
/// descriptors survive into the QuickJS worker image.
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
