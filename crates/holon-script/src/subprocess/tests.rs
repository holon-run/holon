use super::{
    reap_with_wait_target, ChildWaitTarget, FdIsolationOptions, PostSpawnFault, ReapStatus,
    WorkerExecutable, WorkerSubprocess, WorkerTransportError, DEFAULT_SYNC_REAP_TIMEOUT,
};
use crate::limits::ScriptLimits;
use std::io;
use std::time::Duration;

#[cfg(unix)]
use super::{
    apply_fd_isolation_with_ops, probe_pid_state, sweep_deferred_reaper, FdSyscallOps,
    ProcessAliveState, LAST_SPAWNED_PID_FOR_TEST,
};
#[cfg(unix)]
use crate::protocol::{encode_bounded_frame, WorkerToHostFrame};
#[cfg(unix)]
use serde_json::json;
#[cfg(unix)]
use std::collections::BTreeMap;
#[cfg(unix)]
use std::sync::atomic::Ordering;
#[cfg(unix)]
use std::thread;
#[cfg(unix)]
use std::time::Instant;

struct MockWaitTarget {
    outcomes: Vec<io::Result<bool>>,
    idx: usize,
    kills: usize,
}

impl ChildWaitTarget for MockWaitTarget {
    fn try_wait_reap(&mut self) -> io::Result<bool> {
        if self.idx < self.outcomes.len() {
            let res = match &self.outcomes[self.idx] {
                Ok(v) => Ok(*v),
                Err(e) => Err(io::Error::from(e.kind())),
            };
            self.idx += 1;
            res
        } else {
            Ok(false)
        }
    }

    fn send_sigkill(&mut self) {
        self.kills += 1;
    }
}

#[test]
fn reap_state_marks_reaped_strictly_when_wait_succeeds() {
    // 1. If `try_wait` keeps returning `Ok(false)` or `Err`, `reaped` MUST stay `false`.
    let mut reaped = false;
    let mut stuck = MockWaitTarget {
        outcomes: vec![
            Ok(false),
            Err(io::Error::from(io::ErrorKind::Interrupted)),
            Ok(false),
        ],
        idx: 0,
        kills: 0,
    };
    let done = reap_with_wait_target(&mut reaped, &mut stuck, Duration::from_millis(5));
    assert!(!done);
    assert!(
        !reaped,
        "reaped flag must never become true without wait success"
    );
    assert_eq!(stuck.kills, 1);

    // 2. Once `try_wait` returns `Ok(true)`, `reaped` transitions to `true`.
    let mut eventual = MockWaitTarget {
        outcomes: vec![Ok(false), Ok(false), Ok(true)],
        idx: 0,
        kills: 0,
    };
    let done_ok = reap_with_wait_target(&mut reaped, &mut eventual, Duration::from_millis(30));
    assert!(done_ok);
    assert!(reaped);
    assert_eq!(eventual.kills, 1);

    #[cfg(not(unix))]
    {
        let err = WorkerSubprocess::spawn_internal(
            &WorkerExecutable::custom("worker", ["arg"]),
            &ScriptLimits::default(),
            FdIsolationOptions::default(),
            DEFAULT_SYNC_REAP_TIMEOUT,
            PostSpawnFault::None,
        )
        .err()
        .expect("non-unix must refuse spawn cleanly");
        assert_eq!(err, WorkerTransportError::BoundedIoUnsupported);
    }
}

#[cfg(unix)]
struct FakeUnixFdOps {
    close_range_supported: bool,
    proc_fd_supported: bool,
    hard_ceiling: Option<u64>,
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

    fn query_hard_fd_ceiling(&mut self) -> io::Result<Option<u64>> {
        Ok(self.hard_ceiling)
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

    // 1. Degraded to bounded full-range scan (`close_range` + `/proc/self/fd` both unavailable),
    //    with `hard_ceiling = 131_072` (> 65,536!) and open non-CLOEXEC high FD = 70_000 (> 65,536!):
    //    must mark FD 70_000 `FD_CLOEXEC` (never dropping back to 1023 when OPEN_MAX > 65,536!).
    {
        let mut open_fds = BTreeMap::new();
        open_fds.insert(4, 0);
        open_fds.insert(2048, 0);
        open_fds.insert(70_000, 0);
        let mut ops = FakeUnixFdOps {
            close_range_supported: false,
            proc_fd_supported: false,
            hard_ceiling: Some(131_072),
            open_fds,
            fail_getfd_on: None,
            fail_setfd_on: None,
        };
        apply_fd_isolation_with_ops(opts, &mut ops).expect("full [3, 131072) scan must succeed");
        assert_ne!(ops.open_fds[&4] & libc::FD_CLOEXEC, 0);
        assert_ne!(ops.open_fds[&2048] & libc::FD_CLOEXEC, 0);
        assert_ne!(
            ops.open_fds[&70_000] & libc::FD_CLOEXEC,
            0,
            "high FD 70,000 (> 65,536) must receive FD_CLOEXEC"
        );
    }

    // 2. When `close_range` and `/proc/self/fd` are unavailable AND `hard_ceiling` exceeds
    //    `max_fallback_scan` (e.g. 1_048_576) or is `None` (`RLIM_INFINITY`):
    //    must FAIL CLOSED instead of silently truncating at 1024!
    for ceiling in [None, Some(1_048_576)] {
        let mut ops = FakeUnixFdOps {
            close_range_supported: false,
            proc_fd_supported: false,
            hard_ceiling: ceiling,
            open_fds: BTreeMap::from([(1500, 0)]),
            fail_getfd_on: None,
            fail_setfd_on: None,
        };
        let err = apply_fd_isolation_with_ops(opts, &mut ops)
            .expect_err("must refuse when full FD range cannot be guaranteed");
        assert_eq!(err.raw_os_error(), Some(libc::EMFILE));
    }

    // 3. `fcntl(F_SETFD)` failure or non-`EBADF` `fcntl(F_GETFD)` failure is NEVER swallowed
    //    (tested on both `/proc/self/fd` enumeration and full-range fallback).
    for proc_supported in [true, false] {
        let mut ops_set_err = FakeUnixFdOps {
            close_range_supported: false,
            proc_fd_supported: proc_supported,
            hard_ceiling: Some(2048),
            open_fds: BTreeMap::from([(1600, 0)]),
            fail_getfd_on: None,
            fail_setfd_on: Some((1600, libc::EPERM)),
        };
        let err = apply_fd_isolation_with_ops(opts, &mut ops_set_err)
            .expect_err("F_SETFD failure must fail closed");
        assert_eq!(err.raw_os_error(), Some(libc::EPERM));

        let mut ops_get_err = FakeUnixFdOps {
            close_range_supported: false,
            proc_fd_supported: proc_supported,
            hard_ceiling: Some(2048),
            open_fds: BTreeMap::from([(1600, 0)]),
            fail_getfd_on: Some((1600, libc::EACCES)),
            fail_setfd_on: None,
        };
        let err2 = apply_fd_isolation_with_ops(opts, &mut ops_get_err)
            .expect_err("non-EBADF F_GETFD failure must fail closed");
        assert_eq!(err2.raw_os_error(), Some(libc::EACCES));
    }
}

#[cfg(unix)]
struct HarmlessHighFd(libc::c_int);

#[cfg(unix)]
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
            // `F_DUPFD` (unlike `F_DUPFD_CLOEXEC`) leaves `FD_CLOEXEC` cleared on the new high FD.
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

#[cfg(unix)]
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
    //    with high FD >= 1500:
    {
        let degraded_opts = FdIsolationOptions {
            allow_close_range: false,
            allow_proc_fd: true,
            max_fallback_scan: super::MAX_FALLBACK_FD_SCAN,
        };
        let mut w = WorkerSubprocess::spawn_with_fd_options(&exe, &limits, degraded_opts)
            .expect("spawn degraded /proc/self/fd isolation");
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
            "degraded /proc/self/fd fallback must still close high FD {}",
            high_fd.0
        );
        assert!(w.is_reaped());
        assert_eq!(probe_pid_state(pid), ProcessAliveState::NotPresent);
    }

    // 3. Failure mode: disable BOTH `close_range` and `/proc/self/fd` AND set `max_fallback_scan = 64`
    //    (smaller than the process's actual `RLIMIT_NOFILE`), proving `pre_exec` FAILS CLOSED and
    //    refuses to start the subprocess rather than executing with partial FD cleanup!
    {
        let unisolatable_opts = FdIsolationOptions {
            allow_close_range: false,
            allow_proc_fd: false,
            max_fallback_scan: 64,
        };
        let err = match WorkerSubprocess::spawn_with_fd_options(&exe, &limits, unisolatable_opts) {
            Ok(mut unexpected) => {
                let _ = unexpected.kill_and_reap();
                panic!("spawn must fail closed when full FD range cannot be isolated");
            }
            Err(e) => e,
        };
        assert!(matches!(err, WorkerTransportError::SpawnFailed { .. }));
    }
}

#[cfg(unix)]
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

    // Encode 6 frames as hex/octal escapes for `/bin/sh` `printf`, exceeding `sync_channel(2)`
    // capacity so `reader_thread` fills the 2-slot channel and blocks in `tx.send(frame_3)`
    // while the child remains alive in `sleep 30`.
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

    // Give the child 40ms to flush all 6 frames into the pipe so `reader_thread` is parked
    // inside `tx.send(...)` on the full `sync_channel(2)`.
    thread::sleep(Duration::from_millis(40));
    assert!(!worker.is_reaped());
    assert_eq!(probe_pid_state(pid), ProcessAliveState::Alive);

    let t0 = Instant::now();
    let reap_status = worker.kill_and_reap();
    let elapsed = t0.elapsed();

    assert_eq!(
        reap_status,
        ReapStatus::Reaped,
        "kill_and_reap must observe wait success"
    );
    assert!(worker.is_reaped());
    assert!(
        worker.io_threads_joined(),
        "frame_rx must disconnect before join so reader_thread unblocks from full sync_channel(2) and joins cleanly"
    );
    assert!(
        elapsed < Duration::from_millis(200),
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

#[cfg(unix)]
#[test]
fn post_spawn_init_failures_and_deferred_reaper_handoff_never_panic_leak_or_orphan_pid() {
    let limits = ScriptLimits::default();
    let sleep_exe = WorkerExecutable::custom("/bin/sleep", ["30"]);

    // 1. Immediate post-spawn custodianship: injected failures at `set_fd_nonblocking`,
    //    `stdout` reader thread creation, and `stderr` thread creation NEVER panic,
    //    NEVER block unboundedly, return `SpawnFailed`, and reap the spawned OS PID.
    for fault in [
        PostSpawnFault::FailNonblockingSetup,
        PostSpawnFault::FailStdoutThreadSpawn,
        PostSpawnFault::FailStderrThreadSpawn,
    ] {
        LAST_SPAWNED_PID_FOR_TEST.store(0, Ordering::SeqCst);
        let res = WorkerSubprocess::spawn_internal(
            &sleep_exe,
            &limits,
            FdIsolationOptions::default(),
            DEFAULT_SYNC_REAP_TIMEOUT,
            fault,
        );
        let spawned_pid = LAST_SPAWNED_PID_FOR_TEST.load(Ordering::SeqCst);
        assert!(
            spawned_pid > 1,
            "child must have spawned before injected init failure"
        );
        assert!(
            matches!(res, Err(WorkerTransportError::SpawnFailed { .. })),
            "expected SpawnFailed for {:?}",
            fault
        );

        let deadline = Instant::now() + Duration::from_millis(400);
        while Instant::now() < deadline {
            let _ = sweep_deferred_reaper();
            if probe_pid_state(spawned_pid) == ProcessAliveState::NotPresent {
                break;
            }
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

    // 2. Deferred reaping handoff: when synchronous `try_wait()` does not confirm exit
    //    immediately after `SIGKILL`, `kill_and_reap()` returns `ReapStatus::DeferredToReaper`
    //    (`is_reaped() == false`), transfers sole `Child` ownership to `DeferredReaper`
    //    instead of dropping `Child` unreaped, and `DeferredReaper` reaps the PID to `NotPresent`.
    {
        let mut worker = WorkerSubprocess::spawn(&sleep_exe, &limits).expect("spawn sleep child");
        let pid = worker.pid();
        worker.set_force_defer_sync_reap_for_test();

        let status = worker.kill_and_reap();
        assert_eq!(status, ReapStatus::DeferredToReaper);
        assert!(
            !worker.is_reaped(),
            "must NOT claim reaped before wait confirms exit"
        );
        // Drop `WorkerSubprocess` immediately while `DeferredReaper` owns the `Child`.
        drop(worker);

        let deadline = Instant::now() + Duration::from_millis(500);
        while Instant::now() < deadline {
            let pending = sweep_deferred_reaper();
            if pending == 0 && probe_pid_state(pid) == ProcessAliveState::NotPresent {
                break;
            }
            thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(sweep_deferred_reaper(), 0);
        assert_eq!(
            probe_pid_state(pid),
            ProcessAliveState::NotPresent,
            "sole DeferredReaper must reap PID {} completely",
            pid
        );
    }
}
