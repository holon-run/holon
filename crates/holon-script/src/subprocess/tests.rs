use super::{
    release_reaper_hold_gate_for_test, ChildWaitState, ChildWaitTarget, DeferredReaper, ReapStatus,
    WaitedExitInfo, WorkerSubprocess,
};
use std::collections::VecDeque;
use std::io;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

#[cfg(not(target_os = "linux"))]
use super::{WorkerExecutable, WorkerTransportError};
#[cfg(not(target_os = "linux"))]
use crate::limits::ScriptLimits;

#[cfg(unix)]
use super::{apply_fd_isolation_with_ops, FdIsolationOptions, FdSyscallOps};
#[cfg(unix)]
use std::collections::BTreeMap;

#[cfg(target_os = "linux")]
use super::{
    probe_pid_state, PostSpawnFault, ProcessAliveState, SpawnTestConfig, WorkerExecutable,
    WorkerTransportError,
};
#[cfg(target_os = "linux")]
use crate::limits::ScriptLimits;
#[cfg(target_os = "linux")]
use crate::protocol::{encode_bounded_frame, WorkerToHostFrame};
#[cfg(target_os = "linux")]
use serde_json::json;
#[cfg(target_os = "linux")]
use std::sync::atomic::AtomicU32;

struct ScriptedWaitStats {
    polls: AtomicUsize,
    kills: AtomicUsize,
}

impl ScriptedWaitStats {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            polls: AtomicUsize::new(0),
            kills: AtomicUsize::new(0),
        })
    }
}

struct ScriptedWaitTarget {
    outcomes: VecDeque<io::Result<Option<WaitedExitInfo>>>,
    fallback_after_exhausted: fn() -> io::Result<Option<WaitedExitInfo>>,
    stats: Arc<ScriptedWaitStats>,
}

impl ScriptedWaitTarget {
    fn new<I>(
        outcomes: I,
        fallback_after_exhausted: fn() -> io::Result<Option<WaitedExitInfo>>,
        stats: Arc<ScriptedWaitStats>,
    ) -> Box<Self>
    where
        I: IntoIterator<Item = io::Result<Option<WaitedExitInfo>>>,
    {
        Box::new(Self {
            outcomes: outcomes.into_iter().collect(),
            fallback_after_exhausted,
            stats,
        })
    }
}

impl ChildWaitTarget for ScriptedWaitTarget {
    fn try_wait_poll(&mut self) -> io::Result<Option<WaitedExitInfo>> {
        self.stats.polls.fetch_add(1, Ordering::SeqCst);
        self.outcomes
            .pop_front()
            .unwrap_or_else(self.fallback_after_exhausted)
    }

    fn send_sigkill(&mut self) {
        self.stats.kills.fetch_add(1, Ordering::SeqCst);
    }
}

fn ok_exited_zero() -> io::Result<Option<WaitedExitInfo>> {
    Ok(Some(WaitedExitInfo {
        exit_code: Some(0),
        signal: None,
    }))
}

fn ok_still_running() -> io::Result<Option<WaitedExitInfo>> {
    Ok(None)
}

fn err_eintr() -> io::Result<Option<WaitedExitInfo>> {
    Err(io::Error::from(io::ErrorKind::Interrupted))
}

#[cfg(unix)]
fn err_echild() -> io::Result<Option<WaitedExitInfo>> {
    Err(io::Error::from_raw_os_error(libc::ECHILD))
}

#[test]
fn unified_wait_classification_handles_running_transient_errors_and_pre_spawn_reaper() {
    // 1. Pre-spawn reaper startup guarantee: if the background reaper thread cannot be created,
    //    `ensure_started_with` fails closed without falsely latching `sweeper_ready`.
    let local_reaper = DeferredReaper::new();
    let start_err = local_reaper
        .ensure_started_with(|| Err(io::Error::from(io::ErrorKind::WouldBlock)))
        .expect_err("simulated thread exhaustion must fail closed");
    assert_eq!(start_err.kind(), io::ErrorKind::WouldBlock);
    local_reaper
        .ensure_started_with(|| Ok(()))
        .expect("subsequent startup succeeds once resource pressure clears");

    // 2. Already-exited child (`Ok(Some)` on first poll): zero signals sent, `is_reaped() == true`,
    //    and I/O threads joined.
    {
        let stats = ScriptedWaitStats::new();
        let mut worker = WorkerSubprocess::from_injected_child_for_test(
            ScriptedWaitTarget::new([ok_exited_zero()], ok_still_running, Arc::clone(&stats)),
            Duration::from_millis(20),
            Duration::from_millis(50),
            None,
            None,
        )
        .unwrap();
        assert!(worker.kill_and_reap());
        assert_eq!(worker.reap_status(), ReapStatus::Reaped);
        assert!(worker.is_reaped());
        assert!(worker.io_threads_joined());
        assert_eq!(stats.kills.load(Ordering::SeqCst), 0);
        assert_eq!(stats.polls.load(Ordering::SeqCst), 1);
    }

    // 3. Synchronous transient error (`EINTR`) bounded retry:
    //    - initial `EINTR` does NOT send `SIGKILL` (child not confirmed running);
    //    - subsequent `Ok(None)` confirms running -> sends `SIGKILL` once;
    //    - subsequent `EINTR` does NOT re-signal -> final `Ok(Some)` marks `Waited` & joins I/O.
    {
        let stats = ScriptedWaitStats::new();
        let mut worker = WorkerSubprocess::from_injected_child_for_test(
            ScriptedWaitTarget::new(
                [
                    err_eintr(),
                    ok_still_running(),
                    err_eintr(),
                    ok_exited_zero(),
                ],
                ok_still_running,
                Arc::clone(&stats),
            ),
            Duration::from_millis(40),
            Duration::from_millis(50),
            None,
            None,
        )
        .unwrap();
        assert!(worker.kill_and_reap());
        assert!(worker.is_reaped());
        assert!(worker.io_threads_joined());
        assert_eq!(stats.kills.load(Ordering::SeqCst), 1);
    }

    // 4. Transient errors exceeding synchronous window -> handed off to background `DeferredReaper`
    //    without premature signal -> background reaper retries, signals once on `Ok(None)`,
    //    rides out transient `EINTR`, marks `Waited`, and joins I/O threads.
    {
        let stats = ScriptedWaitStats::new();
        let hold_gate = Arc::new(AtomicBool::new(false));
        let mut worker = WorkerSubprocess::from_injected_child_for_test(
            ScriptedWaitTarget::new(
                [
                    err_eintr(),
                    err_eintr(),
                    ok_still_running(),
                    err_eintr(),
                    ok_exited_zero(),
                ],
                ok_exited_zero,
                Arc::clone(&stats),
            ),
            Duration::ZERO,
            Duration::from_millis(50),
            None,
            Some(Arc::clone(&hold_gate)),
        )
        .unwrap();
        let lifecycle = worker.io_lifecycle_for_test();

        let status = worker.kill_and_reap_status();
        assert_eq!(status, ReapStatus::DeferredToReaper);
        assert!(!worker.is_reaped());
        assert!(!worker.io_threads_joined());
        assert_eq!(
            stats.kills.load(Ordering::SeqCst),
            0,
            "transient error without Ok(None) must not send SIGKILL"
        );
        assert!(lifecycle.is_pending_in_deferred_reaper());
        drop(worker);

        release_reaper_hold_gate_for_test(&hold_gate);
        let deadline = Instant::now() + Duration::from_millis(800);
        while Instant::now() < deadline && lifecycle.is_pending_in_deferred_reaper() {
            thread::sleep(Duration::from_millis(2));
        }
        assert!(!lifecycle.is_pending_in_deferred_reaper());
        assert_eq!(lifecycle.child_wait_state(), ChildWaitState::Waited);
        assert!(lifecycle.is_child_waited());
        assert!(lifecycle.all_exited() && lifecycle.all_joined());
        assert_eq!(stats.kills.load(Ordering::SeqCst), 1);
    }
}

#[cfg(unix)]
#[test]
fn echild_lost_wait_ownership_stops_signals_and_retries_without_claiming_reaped_while_joining_io() {
    // 1. Synchronous `ECHILD` on initial poll: zero signals, zero retries, `is_reaped() == false`,
    //    `kill_and_reap() == false` (`ReapStatus::WaitLost`), and I/O threads still joined.
    {
        let stats = ScriptedWaitStats::new();
        let mut worker = WorkerSubprocess::from_injected_child_for_test(
            ScriptedWaitTarget::new([err_echild()], err_echild, Arc::clone(&stats)),
            Duration::from_millis(30),
            Duration::from_millis(50),
            None,
            None,
        )
        .unwrap();
        let lifecycle = worker.io_lifecycle_for_test();

        assert!(!worker.kill_and_reap());
        assert_eq!(worker.reap_status(), ReapStatus::WaitLost);
        assert!(!worker.is_reaped());
        assert_eq!(lifecycle.child_wait_state(), ChildWaitState::WaitLostEchild);
        assert!(worker.io_threads_joined());
        assert_eq!(
            stats.kills.load(Ordering::SeqCst),
            0,
            "initial ECHILD must NEVER send SIGKILL to PID or process group"
        );
        assert_eq!(
            stats.polls.load(Ordering::SeqCst),
            1,
            "ECHILD must stop retrying try_wait immediately"
        );
    }

    // 1b. `graceful_shutdown_or_kill` encountering `ECHILD`: likewise zero signals, zero retries,
    //     `ReapStatus::WaitLost` (`!is_reaped()`), and I/O threads joined.
    {
        let stats = ScriptedWaitStats::new();
        let mut worker = WorkerSubprocess::from_injected_child_for_test(
            ScriptedWaitTarget::new([err_echild()], err_echild, Arc::clone(&stats)),
            Duration::from_millis(30),
            Duration::from_millis(50),
            None,
            None,
        )
        .unwrap();
        assert_eq!(worker.graceful_shutdown_or_kill(), ReapStatus::WaitLost);
        assert!(!worker.is_reaped());
        assert!(worker.io_threads_joined());
        assert_eq!(stats.kills.load(Ordering::SeqCst), 0);
        assert_eq!(stats.polls.load(Ordering::SeqCst), 1);
    }

    // 2. Synchronous `ECHILD` with delayed I/O threads: child handle is retired at `WaitLostEchild`
    //    (zero signals, zero background wait retries), while unfinished I/O threads still transfer
    //    to `DeferredReaper` and get autonomously `.join()`ed without flipping `is_reaped()`.
    {
        let stats = ScriptedWaitStats::new();
        let io_gate = Arc::new((Mutex::new(false), Condvar::new()));
        let mut worker = WorkerSubprocess::from_injected_child_for_test(
            ScriptedWaitTarget::new([err_echild()], err_echild, Arc::clone(&stats)),
            Duration::from_millis(20),
            Duration::from_millis(2),
            Some(Arc::clone(&io_gate)),
            None,
        )
        .unwrap();
        let lifecycle = worker.io_lifecycle_for_test();

        assert_eq!(worker.kill_and_reap_status(), ReapStatus::DeferredToReaper);
        assert!(!worker.is_reaped());
        assert_eq!(lifecycle.child_wait_state(), ChildWaitState::WaitLostEchild);
        assert!(!worker.io_threads_joined());
        assert_eq!(stats.kills.load(Ordering::SeqCst), 0);
        assert_eq!(stats.polls.load(Ordering::SeqCst), 1);
        drop(worker);

        {
            let (lock, cvar) = &*io_gate;
            *lock.lock().unwrap() = true;
            cvar.notify_all();
        }
        let deadline = Instant::now() + Duration::from_millis(800);
        while Instant::now() < deadline && lifecycle.is_pending_in_deferred_reaper() {
            thread::sleep(Duration::from_millis(2));
        }
        assert!(!lifecycle.is_pending_in_deferred_reaper());
        assert_eq!(lifecycle.child_wait_state(), ChildWaitState::WaitLostEchild);
        assert!(!lifecycle.is_child_waited());
        assert!(lifecycle.all_exited() && lifecycle.all_joined());
        assert_eq!(stats.kills.load(Ordering::SeqCst), 0);
        assert_eq!(stats.polls.load(Ordering::SeqCst), 1);
    }

    // 3. Background `DeferredReaper` encountering `ECHILD` after handoff (with delayed I/O threads):
    //    stops retrying/signaling, marks `WaitLostEchild` (`!is_child_waited()`), and still joins I/O!
    {
        let stats = ScriptedWaitStats::new();
        let io_gate = Arc::new((Mutex::new(false), Condvar::new()));
        let hold_gate = Arc::new(AtomicBool::new(false));
        let mut worker = WorkerSubprocess::from_injected_child_for_test(
            ScriptedWaitTarget::new([err_eintr(), err_echild()], err_echild, Arc::clone(&stats)),
            Duration::ZERO,
            Duration::from_millis(2),
            Some(Arc::clone(&io_gate)),
            Some(Arc::clone(&hold_gate)),
        )
        .unwrap();
        let lifecycle = worker.io_lifecycle_for_test();

        assert_eq!(worker.kill_and_reap_status(), ReapStatus::DeferredToReaper);
        assert_eq!(lifecycle.child_wait_state(), ChildWaitState::Unwaited);
        assert_eq!(stats.polls.load(Ordering::SeqCst), 1);
        assert_eq!(stats.kills.load(Ordering::SeqCst), 0);
        drop(worker);

        // Release reaper hold gate while keeping I/O threads blocked so we observe background
        // reaper transition to `WaitLostEchild` and stop polling `try_wait`.
        release_reaper_hold_gate_for_test(&hold_gate);
        let wait_dl = Instant::now() + Duration::from_millis(500);
        while Instant::now() < wait_dl
            && lifecycle.child_wait_state() != ChildWaitState::WaitLostEchild
        {
            thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(lifecycle.child_wait_state(), ChildWaitState::WaitLostEchild);
        assert!(!lifecycle.is_child_waited());
        assert!(
            lifecycle.is_pending_in_deferred_reaper(),
            "DeferredReaper must retain entry until blocked I/O threads finish and join"
        );
        assert_eq!(stats.kills.load(Ordering::SeqCst), 0);
        assert_eq!(stats.polls.load(Ordering::SeqCst), 2);

        // Now release I/O threads and confirm background reaper joins them without any extra polls/signals.
        {
            let (lock, cvar) = &*io_gate;
            *lock.lock().unwrap() = true;
            cvar.notify_all();
        }
        let join_dl = Instant::now() + Duration::from_millis(800);
        while Instant::now() < join_dl && lifecycle.is_pending_in_deferred_reaper() {
            thread::sleep(Duration::from_millis(2));
        }
        assert!(!lifecycle.is_pending_in_deferred_reaper());
        assert!(!lifecycle.is_child_waited());
        assert!(lifecycle.all_exited() && lifecycle.all_joined());
        assert!(lifecycle.was_joined_by_background_reaper());
        assert_eq!(stats.kills.load(Ordering::SeqCst), 0);
        assert_eq!(stats.polls.load(Ordering::SeqCst), 2);
    }
}

#[cfg(not(target_os = "linux"))]
#[test]
fn non_linux_targets_fail_closed_on_worker_spawn() {
    let err = WorkerSubprocess::spawn(
        &WorkerExecutable::custom("/bin/true", std::iter::empty::<&str>()),
        &ScriptLimits::default(),
    )
    .err()
    .expect("non-Linux targets must refuse worker spawn fail-closed");

    #[cfg(unix)]
    assert!(matches!(err, WorkerTransportError::SpawnFailed { .. }));

    #[cfg(not(unix))]
    assert_eq!(err, WorkerTransportError::BoundedIoUnsupported);
}

#[cfg(unix)]
struct FakeUnixFdOps {
    close_range_supported: bool,
    proc_fd_supported: bool,
    open_fds: BTreeMap<libc::c_int, libc::c_int>,
    fail_getfd_on: Option<(libc::c_int, i32)>,
    fail_setfd_on: Option<(libc::c_int, i32)>,
}

#[cfg(unix)]
impl FdSyscallOps for FakeUnixFdOps {
    fn try_close_range_cloexec(&mut self) -> io::Result<bool> {
        Ok(self.close_range_supported)
    }

    fn try_enumerate_open_fds(
        &mut self,
        visit: &mut dyn FnMut(&mut Self, libc::c_int) -> io::Result<()>,
    ) -> io::Result<bool> {
        if !self.proc_fd_supported {
            return Ok(false);
        }
        let fds: Vec<libc::c_int> = self.open_fds.keys().copied().collect();
        for fd in fds {
            visit(self, fd)?;
        }
        Ok(true)
    }

    fn fcntl_getfd(&mut self, fd: libc::c_int) -> io::Result<libc::c_int> {
        if let Some((bad_fd, errno)) = self.fail_getfd_on {
            if bad_fd == fd {
                return Err(io::Error::from_raw_os_error(errno));
            }
        }
        self.open_fds
            .get(&fd)
            .copied()
            .ok_or_else(|| io::Error::from_raw_os_error(libc::EBADF))
    }

    fn fcntl_setfd(&mut self, fd: libc::c_int, flags: libc::c_int) -> io::Result<()> {
        if let Some((bad_fd, errno)) = self.fail_setfd_on {
            if bad_fd == fd {
                return Err(io::Error::from_raw_os_error(errno));
            }
        }
        let Some(slot) = self.open_fds.get_mut(&fd) else {
            return Err(io::Error::from_raw_os_error(libc::EBADF));
        };
        *slot = flags;
        Ok(())
    }
}

#[cfg(unix)]
#[test]
fn fd_isolation_degrades_across_high_fds_and_fails_closed_on_unbounded_or_fcntl_errors() {
    let opts = FdIsolationOptions::default();

    // 1. Degraded to `/proc/self/fd` enumeration (`close_range` unavailable) with open
    //    non-CLOEXEC high FDs (`2048` and `70_000` > 65,536, regardless of `RLIMIT_NOFILE`):
    //    must mark every open FD `>= 3` `FD_CLOEXEC`.
    {
        let mut open_fds = BTreeMap::new();
        open_fds.insert(4, 0);
        open_fds.insert(2048, 0);
        open_fds.insert(70_000, 0);
        let mut ops = FakeUnixFdOps {
            close_range_supported: false,
            proc_fd_supported: true,
            open_fds,
            fail_getfd_on: None,
            fail_setfd_on: None,
        };
        apply_fd_isolation_with_ops(opts, &mut ops)
            .expect("/proc/self/fd enumeration must succeed");
        assert_ne!(ops.open_fds[&4] & libc::FD_CLOEXEC, 0);
        assert_ne!(ops.open_fds[&2048] & libc::FD_CLOEXEC, 0);
        assert_ne!(
            ops.open_fds[&70_000] & libc::FD_CLOEXEC,
            0,
            "high FD 70,000 (> 65,536) must receive FD_CLOEXEC"
        );
    }

    // 2. When neither `close_range` nor `/proc/self/fd` is available, NEVER rely on `rlim_max`
    //    (since pre-existing high FDs survive later `setrlimit` reductions): fail closed (`ENOSYS`)!
    {
        let mut ops = FakeUnixFdOps {
            close_range_supported: false,
            proc_fd_supported: false,
            open_fds: BTreeMap::from([(1500, 0)]),
            fail_getfd_on: None,
            fail_setfd_on: None,
        };
        let err = apply_fd_isolation_with_ops(opts, &mut ops)
            .expect_err("must refuse when provable full-table FD enumeration is unavailable");
        assert_eq!(err.raw_os_error(), Some(libc::ENOSYS));
    }

    // 3. `fcntl(F_SETFD)` failure or `fcntl(F_GETFD)` failure is NEVER swallowed.
    {
        let mut ops_set_err = FakeUnixFdOps {
            close_range_supported: false,
            proc_fd_supported: true,
            open_fds: BTreeMap::from([(70_000, 0)]),
            fail_getfd_on: None,
            fail_setfd_on: Some((70_000, libc::EPERM)),
        };
        let err = apply_fd_isolation_with_ops(opts, &mut ops_set_err)
            .expect_err("F_SETFD failure must fail closed");
        assert_eq!(err.raw_os_error(), Some(libc::EPERM));

        let mut ops_get_err = FakeUnixFdOps {
            close_range_supported: false,
            proc_fd_supported: true,
            open_fds: BTreeMap::from([(70_000, 0)]),
            fail_getfd_on: Some((70_000, libc::EACCES)),
            fail_setfd_on: None,
        };
        let err2 = apply_fd_isolation_with_ops(opts, &mut ops_get_err)
            .expect_err("F_GETFD failure must fail closed");
        assert_eq!(err2.raw_os_error(), Some(libc::EACCES));
    }
}

#[cfg(target_os = "linux")]
struct HarmlessHighFd(libc::c_int);

#[cfg(target_os = "linux")]
impl HarmlessHighFd {
    /// Opens `/dev/null` (zero sensitive data) and duplicates it onto an FD `>= min_fd` (> 1024)
    /// WITHOUT `FD_CLOEXEC`.
    fn open_above(min_fd: libc::c_int) -> Option<Self> {
        unsafe {
            let base = libc::open(
                b"/dev/null\0".as_ptr() as *const libc::c_char,
                libc::O_RDONLY | libc::O_CLOEXEC,
            );
            if base < 0 {
                return None;
            }
            let high = libc::fcntl(base, libc::F_DUPFD, min_fd);
            let _ = libc::close(base);
            if high < 0 {
                return None;
            }
            let flags = libc::fcntl(high, libc::F_GETFD);
            assert!(flags >= 0 && (flags & libc::FD_CLOEXEC) == 0);
            Some(Self(high))
        }
    }
}

#[cfg(target_os = "linux")]
impl Drop for HarmlessHighFd {
    fn drop(&mut self) {
        unsafe {
            let _ = libc::close(self.0);
        }
    }
}

#[cfg(target_os = "linux")]
#[test]
fn real_subprocess_isolates_high_harmless_fd_under_default_and_degraded_modes_and_refuses_when_unisolatable(
) {
    let high_fd = HarmlessHighFd::open_above(1500)
        .expect("RLIMIT_NOFILE should allow duplicating /dev/null above FD 1500");
    assert!(high_fd.0 >= 1500);

    // Probe child: exits 0 ONLY if `/proc/self/fd/<high_fd>` does NOT exist after `execve`!
    let check_cmd = format!("test ! -e /proc/self/fd/{}", high_fd.0);
    let exe = WorkerExecutable::custom("/bin/sh", ["-c", &check_cmd]);
    let limits = ScriptLimits::default();

    // 1. Default mode (`close_range` primary) + high FD >= 1500:
    {
        let mut w =
            WorkerSubprocess::spawn_with_fd_options(&exe, &limits, FdIsolationOptions::default())
                .expect("spawn default FD isolation");
        let pid = w.pid();
        let err = w
            .recv_frame_with_watchdog(Duration::from_millis(300), &super::CancellationToken::new())
            .unwrap_err();
        assert_eq!(
            err,
            WorkerTransportError::WorkerCrashed {
                exit_code: Some(0),
                signal: None,
            },
            "child must confirm high FD {} is absent across exec",
            high_fd.0
        );
        assert!(w.is_reaped());
        assert_eq!(probe_pid_state(pid), ProcessAliveState::NotPresent);
    }

    // 2. Degraded mode (`allow_close_range = false` -> `/proc/self/fd` `SYS_getdents64` fallback)
    //    with high FD >= 1500 AND hard `RLIMIT_NOFILE` lowered to 64 inside the child AFTER the
    //    high FD is already open: `/proc/self/fd` still discovers and closes `high_fd >= 1500`!
    {
        let degraded_opts = FdIsolationOptions {
            allow_close_range: false,
            allow_proc_fd: true,
            lower_rlimit_nofile_in_child: Some(64),
        };
        let mut w = WorkerSubprocess::spawn_with_fd_options(&exe, &limits, degraded_opts)
            .expect("spawn degraded /proc/self/fd isolation under lowered RLIMIT_NOFILE");
        let pid = w.pid();
        let err = w
            .recv_frame_with_watchdog(Duration::from_millis(300), &super::CancellationToken::new())
            .unwrap_err();
        assert_eq!(
            err,
            WorkerTransportError::WorkerCrashed {
                exit_code: Some(0),
                signal: None,
            },
            "degraded /proc/self/fd fallback must still close high FD {} even after lowering hard RLIMIT_NOFILE to 64",
            high_fd.0
        );
        assert!(w.is_reaped());
        assert_eq!(probe_pid_state(pid), ProcessAliveState::NotPresent);
    }

    // 3. Failure mode: high FD (`>= 1500`) is already open, child's hard `RLIMIT_NOFILE` is
    //    subsequently lowered to `64`, AND both reliable enumeration paths (`close_range` and
    //    `/proc/self/fd`) are unavailable -> `pre_exec` MUST fail closed and refuse to start!
    {
        let unisolatable_opts = FdIsolationOptions {
            allow_close_range: false,
            allow_proc_fd: false,
            lower_rlimit_nofile_in_child: Some(64),
        };
        let err = match WorkerSubprocess::spawn_with_fd_options(&exe, &limits, unisolatable_opts) {
            Ok(mut unexpected) => {
                let _ = unexpected.kill_and_reap();
                panic!("spawn must fail closed when high FD is open above lowered RLIMIT_NOFILE and both reliable paths are unavailable");
            }
            Err(e) => e,
        };
        assert!(matches!(err, WorkerTransportError::SpawnFailed { .. }));
    }
}

#[cfg(target_os = "linux")]
#[test]
fn real_subprocess_full_stdout_queue_disconnects_before_join_and_verifies_pid_reaped() {
    let limits = ScriptLimits::default();
    let sample_frame = encode_bounded_frame(
        &WorkerToHostFrame::Completed {
            execution_id: "flood".to_string(),
            worker_pid: 1,
            total_yields: 0,
            value: json!({ "seq": 1 }),
            quickjs_init_us: 1,
            step_js_us: 1,
            cumulative_js_us: 1,
            quickjs_heap_bytes: 1,
        },
        limits.step_frame_max_bytes(),
    )
    .unwrap();

    // Write 6 frames + explicit ready handshake on stderr or stdout? Even simpler: child writes 6
    // frames (filling `sync_channel(2)` and blocking `reader_thread` in `tx.send(frame_3)`) while
    // `frame_rx` already has at least 1 queued frame we can peek/wait via pipe write completion.
    let mut octal_payload = String::new();
    for &b in &sample_frame {
        use std::fmt::Write;
        let _ = write!(&mut octal_payload, "\\{:03o}", b);
    }
    let script = format!(
        "for _i in 1 2 3 4 5 6; do printf '{}'; done; exec sleep 30",
        octal_payload
    );

    let mut worker = WorkerSubprocess::spawn(
        &WorkerExecutable::custom("/bin/sh", ["-c", &script]),
        &limits,
    )
    .expect("spawn chatty worker");
    let pid = worker.pid();

    thread::sleep(Duration::from_millis(40));
    assert!(!worker.is_reaped());
    assert_eq!(probe_pid_state(pid), ProcessAliveState::Alive);

    let t0 = Instant::now();
    let reaped = worker.kill_and_reap();
    let elapsed = t0.elapsed();

    assert!(reaped, "kill_and_reap must observe wait success");
    assert!(worker.is_reaped());
    assert!(
        worker.io_threads_joined(),
        "frame_rx must disconnect before join so reader_thread unblocks from full sync_channel(2) and joins cleanly"
    );
    assert!(
        elapsed < Duration::from_millis(250),
        "kill_and_reap with full stdout queue took too long: {:?}",
        elapsed
    );
    assert_eq!(
        probe_pid_state(pid),
        ProcessAliveState::NotPresent,
        "OS process table entry for child PID {} must be completely reaped",
        pid
    );
}

#[cfg(target_os = "linux")]
#[test]
fn post_spawn_init_failures_and_deferred_reaper_handoff_never_panic_leak_or_orphan_pid() {
    let limits = ScriptLimits::default();
    let sleep_exe = WorkerExecutable::custom("/bin/sleep", ["30"]);

    // 0. Pre-spawn reaper thread exhaustion fails closed BEFORE `Command::spawn()` spawns any PID.
    {
        let pre_spawn_pid = Arc::new(AtomicU32::new(0));
        let err = match WorkerSubprocess::spawn_with_test_config(
            &sleep_exe,
            &limits,
            SpawnTestConfig {
                fail_reaper_start: true,
                spawned_pid_out: Some(Arc::clone(&pre_spawn_pid)),
                ..SpawnTestConfig::default()
            },
        ) {
            Ok(mut unexpected) => {
                let _ = unexpected.kill_and_reap();
                panic!("must refuse worker spawn when background reaper cannot start");
            }
            Err(e) => e,
        };
        assert_eq!(
            err,
            WorkerTransportError::SpawnFailed {
                kind: io::ErrorKind::WouldBlock
            }
        );
        assert_eq!(
            pre_spawn_pid.load(Ordering::SeqCst),
            0,
            "Command::spawn() must not execute when pre-spawn reaper readiness fails"
        );
    }

    // 1. Immediate post-spawn custodianship with per-call PID capture (no global state):
    //    injected failures at `set_fd_nonblocking`, `stdout` reader thread creation, and `stderr`
    //    thread creation NEVER panic, NEVER block unboundedly, return `SpawnFailed`, and reap PID.
    for fault in [
        PostSpawnFault::FailNonblockingSetup,
        PostSpawnFault::FailStdoutThreadSpawn,
        PostSpawnFault::FailStderrThreadSpawn,
    ] {
        let captured_pid = Arc::new(AtomicU32::new(0));
        let res = WorkerSubprocess::spawn_with_test_config(
            &sleep_exe,
            &limits,
            SpawnTestConfig {
                fault,
                spawned_pid_out: Some(Arc::clone(&captured_pid)),
                ..SpawnTestConfig::default()
            },
        );
        let spawned_pid = captured_pid.load(Ordering::SeqCst);
        assert!(
            spawned_pid > 1,
            "child must have spawned before injected init failure"
        );
        assert!(
            matches!(res, Err(WorkerTransportError::SpawnFailed { .. })),
            "expected SpawnFailed for {:?}",
            fault
        );

        let deadline = Instant::now() + Duration::from_millis(600);
        while Instant::now() < deadline
            && probe_pid_state(spawned_pid) != ProcessAliveState::NotPresent
        {
            thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(
            probe_pid_state(spawned_pid),
            ProcessAliveState::NotPresent,
            "PID {} leaked after post-spawn fault {:?}",
            spawned_pid,
            fault
        );
    }

    // 2. Deferred reaping handoff with pre-installed per-entry `reaper_hold_gate` (no background
    //    sweeper race before assertions, no cross-test global pending count):
    {
        let hold_gate = Arc::new(AtomicBool::new(false));
        let mut worker = WorkerSubprocess::spawn_with_test_config(
            &sleep_exe,
            &limits,
            SpawnTestConfig {
                reaper_hold_gate: Some(Arc::clone(&hold_gate)),
                force_defer_sync_reap: true,
                ..SpawnTestConfig::default()
            },
        )
        .expect("spawn sleep child");
        let pid = worker.pid();
        let lifecycle = worker.io_lifecycle_for_test();

        let status = worker.kill_and_reap_status();
        assert_eq!(status, ReapStatus::DeferredToReaper);
        assert!(
            !worker.is_reaped(),
            "must NOT claim child_waited before wait confirms exit"
        );
        assert!(
            !worker.io_threads_joined(),
            "handle transfer to DeferredReaper must NOT masquerade as joined before JoinHandle::join()"
        );
        assert!(lifecycle.is_pending_in_deferred_reaper());
        drop(worker);

        release_reaper_hold_gate_for_test(&hold_gate);

        let deadline = Instant::now() + Duration::from_millis(800);
        while Instant::now() < deadline {
            if !lifecycle.is_pending_in_deferred_reaper()
                && lifecycle.is_child_waited()
                && lifecycle.all_exited()
                && lifecycle.all_joined()
                && probe_pid_state(pid) == ProcessAliveState::NotPresent
            {
                break;
            }
            thread::sleep(Duration::from_millis(2));
        }
        assert!(!lifecycle.is_pending_in_deferred_reaper());
        assert!(lifecycle.is_child_waited());
        assert_eq!(
            probe_pid_state(pid),
            ProcessAliveState::NotPresent,
            "sole DeferredReaper must reap PID {} completely without manual sweep",
            pid
        );
        assert!(lifecycle.all_exited() && lifecycle.all_joined());
        assert!(lifecycle.was_joined_by_background_reaper());
    }

    // 3. Delayed I/O thread termination (pre-installed barrier gate AND real OS detached pipe-holder):
    //    `child_wait_state == Waited` and `all_joined` are recorded separately; unfinished I/O
    //    `JoinHandle`s are retained and autonomously `.join()`ed by background `DeferredReaper`.
    {
        // 3a. Barrier gate pre-installed BEFORE `/bin/true` and its I/O threads spawn:
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let mut worker = WorkerSubprocess::spawn_with_test_config(
            &WorkerExecutable::custom("/bin/true", std::iter::empty::<&str>()),
            &limits,
            SpawnTestConfig {
                join_sync_timeout: Some(Duration::from_millis(5)),
                io_exit_gate: Some(Arc::clone(&gate)),
                ..SpawnTestConfig::default()
            },
        )
        .expect("spawn /bin/true with pre-installed I/O exit gate");
        let pid = worker.pid();
        let lifecycle = worker.io_lifecycle_for_test();

        let status = worker.kill_and_reap_status();
        assert_eq!(
            status,
            ReapStatus::DeferredToReaper,
            "must report DeferredToReaper while I/O threads remain gated"
        );
        assert_eq!(probe_pid_state(pid), ProcessAliveState::NotPresent);
        assert!(
            worker.is_reaped() && lifecycle.is_child_waited(),
            "child_waited must be recorded separately once waitpid reaps /bin/true"
        );
        assert!(!worker.io_threads_joined());
        assert!(!lifecycle.all_exited() && !lifecycle.all_joined());
        assert!(lifecycle.is_pending_in_deferred_reaper());

        drop(worker);
        assert!(!lifecycle.all_exited() && !lifecycle.all_joined());
        assert!(lifecycle.is_pending_in_deferred_reaper());

        {
            let (lock, cvar) = &*gate;
            let mut open = lock.lock().unwrap();
            *open = true;
            cvar.notify_all();
        }

        let deadline = Instant::now() + Duration::from_millis(800);
        while Instant::now() < deadline && lifecycle.is_pending_in_deferred_reaper() {
            thread::sleep(Duration::from_millis(2));
        }
        assert!(!lifecycle.is_pending_in_deferred_reaper());
        assert!(lifecycle.all_exited() && lifecycle.all_joined());
        assert!(lifecycle.was_joined_by_background_reaper());

        // 3b. Real OS delayed pipe EOF via detached `setsid()` grandchild holding pipes open 200ms:
        let ready_wire = encode_bounded_frame(
            &WorkerToHostFrame::CandidateValid {
                request_id: "rdy".to_string(),
                worker_pid: 1,
                quickjs_init_us: 1,
                validate_js_us: 1,
                quickjs_heap_bytes: 1,
            },
            limits.step_frame_max_bytes(),
        )
        .unwrap();
        let hex_ready: String = ready_wire.iter().map(|b| format!("{:02x}", b)).collect();
        let pipe_holder_py = format!(
            "import os, sys, time\npid = os.fork()\nif pid > 0:\n    os._exit(0)\nos.setsid()\nsys.stdout.buffer.write(bytes.fromhex('{}'))\nsys.stdout.buffer.flush()\ntime.sleep(0.20)\nos._exit(0)\n",
            hex_ready
        );
        let mut pipe_worker = WorkerSubprocess::spawn_with_test_config(
            &WorkerExecutable::custom("python3", ["-I", "-c", &pipe_holder_py]),
            &limits,
            SpawnTestConfig {
                join_sync_timeout: Some(Duration::from_millis(5)),
                ..SpawnTestConfig::default()
            },
        )
        .expect("spawn delayed pipe holder");
        let direct_pid = pipe_worker.pid();
        let pipe_lifecycle = pipe_worker.io_lifecycle_for_test();

        let _ = pipe_worker
            .recv_frame_with_watchdog(Duration::from_millis(800), &super::CancellationToken::new())
            .expect("handshake frame after fork");

        let pipe_status = pipe_worker.kill_and_reap_status();
        assert_eq!(pipe_status, ReapStatus::DeferredToReaper);
        assert_eq!(probe_pid_state(direct_pid), ProcessAliveState::NotPresent);
        assert!(pipe_worker.is_reaped() && pipe_lifecycle.is_child_waited());
        assert!(!pipe_worker.io_threads_joined());
        assert!(!pipe_lifecycle.all_joined());
        assert!(pipe_lifecycle.is_pending_in_deferred_reaper());
        drop(pipe_worker);

        let pipe_deadline = Instant::now() + Duration::from_millis(1200);
        while Instant::now() < pipe_deadline && pipe_lifecycle.is_pending_in_deferred_reaper() {
            thread::sleep(Duration::from_millis(4));
        }
        assert!(!pipe_lifecycle.is_pending_in_deferred_reaper());
        assert!(pipe_lifecycle.all_exited() && pipe_lifecycle.all_joined());
        assert!(pipe_lifecycle.was_joined_by_background_reaper());
    }
}
