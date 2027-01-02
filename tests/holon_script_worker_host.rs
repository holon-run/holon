//! Integration verification that the primary `holon` binary executes its internal
//! `__holon-script-worker` subcommand as an isolated resident QuickJS Generator worker (#6203).

#[cfg(not(target_os = "linux"))]
#[test]
fn non_linux_host_refuses_worker_spawn_fail_closed() {
    use holon_script::{
        CandidateRejectError, ProgramHost, ScriptLimits, WorkerExecutable, WorkerTransportError,
    };
    use std::path::PathBuf;

    let host = ProgramHost::new(
        WorkerExecutable::holon_subcommand(PathBuf::from(env!("CARGO_BIN_EXE_holon"))),
        ScriptLimits::default(),
    );
    let err = host
        .publish_candidate("export function* main() { return 1; }")
        .expect_err("non-Linux targets must fail closed when full FD isolation or bounded pipe I/O is unavailable");
    assert!(matches!(
        err,
        CandidateRejectError::Transport(
            WorkerTransportError::SpawnFailed { .. } | WorkerTransportError::BoundedIoUnsupported
        )
    ));
}

#[cfg(target_os = "linux")]
use holon_script::{
    measure_bounded_worker_costs, probe_pid_state, CancellationToken, CountingFakeDriver,
    DiagnosticPhase, DriverDispatchOutcome, FakeStepRule, PermissionPolicy, PermissionTarget,
    ProcessAliveState, ProgramHost, ProtocolError, ResponseRejectError, ScriptDiagnosticCode,
    ScriptLimits, SessionResponse, SessionResponsePayload, SessionStep, TerminationReason,
    TurnBudget, TurnOutcome, WorkerExecutable, WorkerFailureKind,
};
#[cfg(target_os = "linux")]
use serde_json::json;
#[cfg(target_os = "linux")]
use std::io::Write;
#[cfg(target_os = "linux")]
use std::path::PathBuf;
#[cfg(target_os = "linux")]
use std::sync::{Arc, RwLock};
#[cfg(target_os = "linux")]
use std::thread;
#[cfg(target_os = "linux")]
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
fn holon_worker_executable() -> WorkerExecutable {
    WorkerExecutable::holon_subcommand(PathBuf::from(env!("CARGO_BIN_EXE_holon")))
}

#[cfg(target_os = "linux")]
fn assert_reaped(pid: u32) {
    let deadline = Instant::now() + Duration::from_millis(600);
    while Instant::now() < deadline {
        if probe_pid_state(pid) == ProcessAliveState::NotPresent {
            return;
        }
        thread::sleep(Duration::from_millis(5));
    }
    panic!("holon worker child pid {} was not reaped", pid);
}

#[cfg(target_os = "linux")]
#[test]
fn holon_binary_internal_worker_subcommand_runs_resident_turn_and_contains_faults() {
    let mut limits = ScriptLimits::default();
    limits.max_single_js_ms = 80;
    limits.watchdog_grace_ms = 120;

    let host = ProgramHost::new(holon_worker_executable(), limits);
    let v1 = host
        .publish_candidate(
            r#"
            export function* main(self, input) {
              let items;
              try {
                items = yield self.tool("ListItems", { limit: input.limit });
              } catch (err) {
                items = [{ fallback_from: err.code }];
              }
              const verdict = yield self.think({ instruction: input.instruction, items });
              return { items_count: items.length, verdict };
            }
            "#,
        )
        .expect("validate v1 via holon binary");
    assert_eq!(v1.version, 1);

    let perms = Arc::new(RwLock::new(PermissionPolicy::allow_all_tools([
        "ListItems",
    ])));
    let mut driver = CountingFakeDriver::new();
    driver.push_tool_recoverable_error("ListItems", "TEMP_UNAVAILABLE", "retry or fallback");
    driver.push_think_value(json!("approved_with_fallback"));

    let out = host
        .run_turn(
            json!({ "limit": 5, "instruction": "triage" }),
            Arc::clone(&perms),
            TurnBudget::default(),
            CancellationToken::new(),
            &mut driver,
        )
        .expect("run_turn via holon binary");

    assert_eq!(driver.tool_call_count("ListItems"), 1);
    assert_eq!(driver.think_calls(), 1);
    match out {
        TurnOutcome::Completed {
            candidate_value,
            telemetry,
        } => {
            assert_eq!(
                candidate_value,
                json!({
                    "items_count": 1,
                    "verdict": "approved_with_fallback"
                })
            );
            assert_eq!(telemetry.yield_count, 2);
            assert_reaped(telemetry.worker_pid.unwrap());
        }
        other => panic!("expected Completed, got {:?}", other),
    }

    // Verify timeout & worker reaping through the real `holon` binary as well.
    host.publish_candidate(r#"export function* main() { while (true) {} }"#)
        .expect("publish spin");
    let timeout_out = host
        .run_turn(
            json!({}),
            perms,
            TurnBudget::default(),
            CancellationToken::new(),
            &mut CountingFakeDriver::new(),
        )
        .unwrap();
    match timeout_out {
        TurnOutcome::Terminated {
            reason:
                TerminationReason::ScriptFailure {
                    kind: WorkerFailureKind::SingleStepCpuTimeout,
                    ..
                },
            telemetry,
            ..
        } => assert_reaped(telemetry.worker_pid.unwrap()),
        other => panic!(
            "expected SingleStepCpuTimeout from holon worker, got {:?}",
            other
        ),
    }
}

#[cfg(target_os = "linux")]
#[test]
fn holon_binary_worker_enforces_review_regressions_end_to_end() {
    const MARKER: &str = "HOLON_BIN_CANARY_MARKER_6203";

    let mut limits = ScriptLimits::default();
    limits.max_driver_wait_ms = 30;
    let host = ProgramHost::new(holon_worker_executable(), limits);

    // 1) Oversized mutating response (`'a' * 262144`) + queued `true`: 1 call, terminal, no fallback.
    // 2) `side_hook` revoking `Save` right before returning on `return yield`: terminal PermissionDenied.
    // 3) 30ms driver wait timeout on 300ms delayed `FakeStepRule`: aborts in < 140ms.
    host.publish_candidate(
        r#"
        export function* main(self) {
          return yield self.tool("Save", {});
        }
        "#,
    )
    .unwrap();

    {
        let perms = Arc::new(RwLock::new(
            PermissionPolicy::default().with_mutating_tool("Save"),
        ));
        let mut drv = CountingFakeDriver::new();
        drv.push_tool_value("Save", json!("a".repeat(262_144)));
        drv.push_tool_value("Save", json!(true));
        let out = host
            .run_turn(
                json!({}),
                perms,
                TurnBudget::default(),
                CancellationToken::new(),
                &mut drv,
            )
            .unwrap();
        assert_eq!(drv.tool_call_count("Save"), 1);
        assert!(matches!(
            out,
            TurnOutcome::Terminated {
                reason: TerminationReason::InvalidDriverResponse {
                    step_seq: 0,
                    error: ProtocolError::PayloadTooLarge { .. },
                },
                fallback_to_default_allowed: false,
                ..
            }
        ));
    }

    {
        let perms = Arc::new(RwLock::new(
            PermissionPolicy::default().with_mutating_tool("Save"),
        ));
        let perms_hook = Arc::clone(&perms);
        let mut drv = CountingFakeDriver::new();
        drv.push_tool_rule(
            "Save",
            FakeStepRule {
                delay: Duration::ZERO,
                side_hook: Some(Box::new(move || {
                    perms_hook.write().unwrap().allowed_tools.remove("Save");
                })),
                outcome: DriverDispatchOutcome::Resolve(json!(true)),
            },
        );
        let out = host
            .run_turn(
                json!({}),
                perms,
                TurnBudget::default(),
                CancellationToken::new(),
                &mut drv,
            )
            .unwrap();
        assert_eq!(drv.tool_call_count("Save"), 1);
        assert!(matches!(
            out,
            TurnOutcome::Terminated {
                reason: TerminationReason::PermissionDenied {
                    step_seq: 0,
                    target: PermissionTarget::Tool,
                },
                fallback_to_default_allowed: false,
                ..
            }
        ));
    }

    {
        let perms = Arc::new(RwLock::new(
            PermissionPolicy::default().with_mutating_tool("Save"),
        ));
        let mut drv = CountingFakeDriver::new();
        drv.push_tool_rule(
            "Save",
            FakeStepRule {
                delay: Duration::from_millis(300),
                side_hook: None,
                outcome: DriverDispatchOutcome::Resolve(json!(true)),
            },
        );
        let t0 = Instant::now();
        let out = host
            .run_turn(
                json!({}),
                perms,
                TurnBudget::default(),
                CancellationToken::new(),
                &mut drv,
            )
            .unwrap();
        assert!(t0.elapsed() < Duration::from_millis(150));
        assert!(matches!(
            out,
            TurnOutcome::Terminated {
                reason: TerminationReason::DriverWaitTimeout { timeout_ms: 30, .. },
                fallback_to_default_allowed: false,
                ..
            }
        ));
    }

    // 4) 60k source + 240k input succeeds on real `holon` binary; `throw Error(input)` leaks zero markers.
    let big_host = ProgramHost::new(holon_worker_executable(), ScriptLimits::default());
    let src_60k = format!(
        "export function* main(_self, input) {{\n  const pad = \"{}\";\n  if (input.fail) throw new Error(JSON.stringify(input));\n  return pad.length + input.blob.length;\n}}\n",
        "m".repeat(60 * 1024)
    );
    big_host.publish_candidate(src_60k).unwrap();
    let ok_big = big_host
        .run_turn(
            json!({ "fail": false, "blob": "b".repeat(240 * 1024) }),
            Arc::new(RwLock::new(PermissionPolicy::default())),
            TurnBudget::default(),
            CancellationToken::new(),
            &mut CountingFakeDriver::new(),
        )
        .unwrap();
    assert!(matches!(
        ok_big,
        TurnOutcome::Completed { ref candidate_value, .. } if candidate_value == &json!(300 * 1024)
    ));

    let err_marker = big_host
        .run_turn(
            json!({ "fail": true, "secret": MARKER, "blob": "x" }),
            Arc::new(RwLock::new(PermissionPolicy::default())),
            TurnBudget::default(),
            CancellationToken::new(),
            &mut CountingFakeDriver::new(),
        )
        .unwrap();
    assert!(matches!(
        err_marker,
        TurnOutcome::Terminated {
            reason: TerminationReason::ScriptFailure {
                phase: DiagnosticPhase::TurnBootstrap,
                kind: WorkerFailureKind::UncaughtException,
                code: ScriptDiagnosticCode::UncaughtJsException,
            },
            ..
        }
    ));
    assert!(!format!("{:?}", err_marker).contains(MARKER));

    // 5) High-numbered harmless `/dev/null` FD (>= 1500) is closed across `execve` in real `holon` worker.
    #[cfg(target_os = "linux")]
    unsafe {
        let null_fd = libc::open(
            b"/dev/null\0".as_ptr() as *const libc::c_char,
            libc::O_RDONLY | libc::O_CLOEXEC,
        );
        assert!(null_fd >= 0);
        let high_fd = libc::fcntl(null_fd, libc::F_DUPFD, 1500);
        let _ = libc::close(null_fd);
        assert!(high_fd >= 1500);

        let mut sess = host
            .start_session(
                json!({}),
                Arc::new(RwLock::new(
                    PermissionPolicy::default().with_mutating_tool("Save"),
                )),
                TurnBudget::default(),
                CancellationToken::new(),
            )
            .unwrap();
        let pid = sess.worker_pid().unwrap();
        let child_fd_path = format!("/proc/{}/fd/{}", pid, high_fd);
        let leaked = std::path::Path::new(&child_fd_path).exists();
        let _ = sess.terminate_immediately(TerminationReason::Cancelled);
        let _ = libc::close(high_fd);
        assert!(
            !leaked,
            "real holon worker must not inherit high FD {}",
            high_fd
        );
        assert_reaped(pid);
    }

    // 6) Exact round-2 counterexamples on real `holon` binary:
    //    - `max_driver_wait_ms = 5` + `FakeStepRule.delay = 5001us` -> DriverWaitTimeout (never Completed);
    //    - unmarked tool returning `UncertainWriteOutcome` + `side_hook` revocation -> UncertainWriteOutcome, fallback=false.
    {
        let mut tight_limits = ScriptLimits::default();
        tight_limits.max_driver_wait_ms = 5;
        let tight_host = ProgramHost::new(holon_worker_executable(), tight_limits);
        tight_host
            .publish_candidate(
                r#"export function* main(self) { return yield self.tool("Op", {}); }"#,
            )
            .unwrap();

        let perms_5001 = Arc::new(RwLock::new(PermissionPolicy::allow_all_tools(["Op"])));
        let mut drv_5001 = CountingFakeDriver::new();
        drv_5001.push_tool_rule(
            "Op",
            FakeStepRule {
                delay: Duration::from_micros(5_001),
                side_hook: None,
                outcome: DriverDispatchOutcome::Resolve(json!("ok")),
            },
        );
        let out_5001 = tight_host
            .run_turn(
                json!({}),
                perms_5001,
                TurnBudget::default(),
                CancellationToken::new(),
                &mut drv_5001,
            )
            .unwrap();
        assert!(matches!(
            out_5001,
            TurnOutcome::Terminated {
                reason: TerminationReason::DriverWaitTimeout {
                    step_seq: 0,
                    timeout_ms: 5,
                },
                ..
            }
        ));

        let perms_unc = Arc::new(RwLock::new(PermissionPolicy::allow_all_tools(["Op"])));
        let perms_unc_hook = Arc::clone(&perms_unc);
        let mut drv_unc = CountingFakeDriver::new();
        drv_unc.push_tool_rule(
            "Op",
            FakeStepRule {
                delay: Duration::ZERO,
                side_hook: Some(Box::new(move || {
                    perms_unc_hook.write().unwrap().allowed_tools.remove("Op");
                })),
                outcome: DriverDispatchOutcome::UncertainWriteOutcome {
                    detail: "uncertain".to_string(),
                },
            },
        );
        let out_unc = tight_host
            .run_turn(
                json!({}),
                perms_unc,
                TurnBudget::default(),
                CancellationToken::new(),
                &mut drv_unc,
            )
            .unwrap();
        assert!(matches!(
            out_unc,
            TurnOutcome::Terminated {
                reason: TerminationReason::UncertainWriteOutcome { step_seq: 0 },
                fallback_to_default_allowed: false,
                ..
            }
        ));

        // Manual 5ms ticket + 25ms sleep on real `holon` binary -> DriverWaitTimeout + reaped.
        let mut manual_exp = tight_host
            .start_session(
                json!({}),
                Arc::new(RwLock::new(PermissionPolicy::allow_all_tools(["Op"]))),
                TurnBudget::default(),
                CancellationToken::new(),
            )
            .unwrap();
        let exp_pid = manual_exp.worker_pid().unwrap();
        let SessionStep::Pending(exp_t) = manual_exp.current_step() else {
            panic!("expected pending Op ticket");
        };
        thread::sleep(Duration::from_millis(25));
        let exp_step = manual_exp
            .submit_response(SessionResponse {
                execution_id: exp_t.execution_id.clone(),
                step_seq: exp_t.step_seq,
                request_id: exp_t.request_id.clone(),
                payload: SessionResponsePayload::Value(json!("late")),
            })
            .unwrap();
        assert!(matches!(
            exp_step,
            SessionStep::Finished(TurnOutcome::Terminated {
                reason: TerminationReason::DriverWaitTimeout {
                    step_seq: 0,
                    timeout_ms: 5,
                },
                ..
            })
        ));
        assert_reaped(exp_pid);
        assert_eq!(
            manual_exp
                .submit_response(SessionResponse {
                    execution_id: exp_t.execution_id,
                    step_seq: exp_t.step_seq,
                    request_id: exp_t.request_id,
                    payload: SessionResponsePayload::Value(json!("late2")),
                })
                .unwrap_err(),
            ResponseRejectError::SessionNotPending
        );

        // Manual mutating `Save` ticket handed out -> revoked -> submitted -> fallback=false, mutating_dispatches=0.
        let mut manual_save_perms = PermissionPolicy::default().with_mutating_tool("Op");
        let shared_save_perms = Arc::new(RwLock::new(manual_save_perms.clone()));
        let mut wide_limits = ScriptLimits::default();
        wide_limits.max_driver_wait_ms = 5_000;
        let save_host = ProgramHost::new(holon_worker_executable(), wide_limits);
        save_host
            .publish_candidate(
                r#"export function* main(self) { return yield self.tool("Op", {}); }"#,
            )
            .unwrap();
        let mut manual_mut = save_host
            .start_session(
                json!({}),
                Arc::clone(&shared_save_perms),
                TurnBudget::default(),
                CancellationToken::new(),
            )
            .unwrap();
        let mut_pid = manual_mut.worker_pid().unwrap();
        let SessionStep::Pending(mut_t) = manual_mut.current_step() else {
            panic!("expected pending mutating Op ticket");
        };
        manual_save_perms.allowed_tools.remove("Op");
        manual_save_perms.tool_side_effects.clear();
        *shared_save_perms.write().unwrap() = manual_save_perms;
        let rev_step = manual_mut
            .submit_response(SessionResponse {
                execution_id: mut_t.execution_id,
                step_seq: mut_t.step_seq,
                request_id: mut_t.request_id,
                payload: SessionResponsePayload::Value(json!(true)),
            })
            .unwrap();
        assert!(matches!(
            rev_step,
            SessionStep::Finished(TurnOutcome::Terminated {
                reason: TerminationReason::PermissionDenied {
                    step_seq: 0,
                    target: PermissionTarget::Tool,
                },
                fallback_to_default_allowed: false,
                ref telemetry,
            }) if telemetry.mutating_dispatches == 0
        ));
        assert_reaped(mut_pid);
    }
}

#[cfg(target_os = "linux")]
#[test]
fn holon_binary_worker_bounded_cost_and_memory_profile() {
    let report = measure_bounded_worker_costs(holon_worker_executable(), 12, 24)
        .expect("measure real holon worker costs");
    assert_eq!(report.cold_start_total_us.samples, 12);
    assert_eq!(report.in_turn_resident_ipc_step_us.samples, 24);
    assert!(report.cold_start_total_us.p50_us > 0);
    assert!(report.in_turn_resident_ipc_step_us.p50_us > 0);
    let _ = writeln!(
        std::io::stderr(),
        "holon-binary-worker cost sample: {}",
        serde_json::to_string(&report).unwrap()
    );
}
