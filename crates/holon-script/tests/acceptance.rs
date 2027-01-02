#![cfg(target_os = "linux")]

use holon_script::{
    measure_bounded_worker_costs, probe_pid_state, BudgetLimitKind, CancellationToken,
    CandidateRejectError, CountingFakeDriver, DiagnosticPhase, DriverDispatchOutcome, FakeStepRule,
    PermissionPolicy, PermissionTarget, ProcessAliveState, ProgramHost, ProtocolError,
    RecordedCallKind, ResponseRejectError, ScriptDiagnosticCode, ScriptLimits, ScriptRequest,
    SessionResponse, SessionResponsePayload, SessionStep, TerminationReason, TurnBudget,
    TurnOutcome, WorkerExecutable, WorkerFailureKind, WorkerTransportError,
};
use serde_json::json;
use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{Arc, RwLock};
use std::thread;
use std::time::{Duration, Instant};

fn worker_executable() -> WorkerExecutable {
    WorkerExecutable::holon_subcommand(PathBuf::from(env!("CARGO_BIN_EXE_holon-script-worker")))
}

fn assert_reaped_eventually(pid: u32) {
    let deadline = Instant::now() + Duration::from_millis(600);
    loop {
        let st = probe_pid_state(pid);
        if st == ProcessAliveState::NotPresent {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "worker pid {} was not reaped in time (state={:?})",
            pid,
            st
        );
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn direct_return_and_unyielded_constructors_trigger_zero_calls() {
    let host = ProgramHost::new(worker_executable(), ScriptLimits::default());
    host.publish_candidate(
        r#"
        export function* main(self, input) {
          const _unusedThink = self.think({ instruction: "never yielded" });
          const _unusedTool = self.tool("ListItems", { limit: 5 });
          return { greeting: "hello " + input.user, direct: true };
        }
        "#,
    )
    .expect("valid candidate");

    let perms = Arc::new(RwLock::new(PermissionPolicy::allow_all_tools([
        "ListItems",
    ])));
    let mut driver = CountingFakeDriver::new();

    let out = host
        .run_turn(
            json!({ "user": "alice" }),
            perms,
            TurnBudget::default(),
            CancellationToken::new(),
            &mut driver,
        )
        .expect("run_turn");

    assert_eq!(driver.think_calls(), 0);
    assert_eq!(driver.tool_calls(), 0);
    match out {
        TurnOutcome::Completed {
            candidate_value,
            telemetry,
        } => {
            assert_eq!(
                candidate_value,
                json!({ "greeting": "hello alice", "direct": true })
            );
            assert_eq!(telemetry.yield_count, 0);
            assert_reaped_eventually(telemetry.worker_pid.unwrap());
        }
        other => panic!("expected Completed, got {:?}", other),
    }
}

#[test]
fn resident_multistep_yield_star_local_state_and_recoverable_error_catch_keep_single_worker() {
    let host = ProgramHost::new(worker_executable(), ScriptLimits::default());
    host.publish_candidate(
        r#"
        let moduleInitRuns = 0;
        moduleInitRuns += 1;

        function* fetchWithFallback(self, primaryLimit) {
          let attempts = 0;
          try {
            attempts += 1;
            return yield self.tool("ListItems", { limit: primaryLimit });
          } catch (err) {
            attempts += 1;
            const backup = yield self.tool("ListBackupItems", {
              failed_code: err.code,
              retryable: err.retryable,
              attempts
            });
            return backup;
          }
        }

        export function* main(self, input) {
          let localCounter = 10;
          const items = yield* fetchWithFallback(self, input.limit);
          localCounter += items.length;

          let summary;
          try {
            summary = yield self.think({ instruction: input.instruction, count: localCounter });
          } catch (modelErr) {
            summary = yield self.think({
              instruction: "fallback:" + modelErr.code,
              count: localCounter
            });
          }

          return {
            module_inits: moduleInitRuns,
            local_counter: localCounter,
            items,
            summary
          };
        }
        "#,
    )
    .expect("valid candidate");

    let perms = Arc::new(RwLock::new(PermissionPolicy::allow_all_tools([
        "ListItems",
        "ListBackupItems",
    ])));
    let mut driver = CountingFakeDriver::new();
    driver.push_tool_recoverable_error("ListItems", "UPSTREAM_429", "rate limited");
    driver.push_tool_value("ListBackupItems", json!(["item_a", "item_b", "item_c"]));
    driver.push_think_recoverable_error("MODEL_OVERLOADED", "try concise prompt");
    driver.push_think_value(json!({ "decision": "summarized_3_items" }));

    let out = host
        .run_turn(
            json!({ "limit": 10, "instruction": "review" }),
            perms,
            TurnBudget::default(),
            CancellationToken::new(),
            &mut driver,
        )
        .expect("run_turn");

    assert_eq!(driver.tool_call_count("ListItems"), 1);
    assert_eq!(driver.tool_call_count("ListBackupItems"), 1);
    assert_eq!(driver.think_calls(), 2);
    assert_eq!(driver.total_calls(), 4);

    let kinds: Vec<&RecordedCallKind> = driver.call_log().iter().map(|c| &c.kind).collect();
    assert_eq!(
        kinds,
        vec![
            &RecordedCallKind::Tool {
                name: "ListItems".to_string()
            },
            &RecordedCallKind::Tool {
                name: "ListBackupItems".to_string()
            },
            &RecordedCallKind::Think,
            &RecordedCallKind::Think,
        ]
    );

    let prev_pid;
    match out {
        TurnOutcome::Completed {
            candidate_value,
            telemetry,
        } => {
            assert_eq!(candidate_value["module_inits"], 1);
            assert_eq!(candidate_value["local_counter"], 13);
            assert_eq!(candidate_value["summary"]["decision"], "summarized_3_items");
            assert_eq!(telemetry.yield_count, 4);
            prev_pid = telemetry.worker_pid.unwrap();
            assert_reaped_eventually(prev_pid);
        }
        other => panic!("expected Completed, got {:?}", other),
    }

    let mut second_drv = CountingFakeDriver::new();
    second_drv.push_tool_value("ListItems", json!(["only_one"]));
    second_drv.push_think_value(json!({ "decision": "ok" }));
    let second_out = host
        .run_turn(
            json!({ "limit": 1, "instruction": "second_turn" }),
            Arc::new(RwLock::new(PermissionPolicy::allow_all_tools([
                "ListItems",
            ]))),
            TurnBudget::default(),
            CancellationToken::new(),
            &mut second_drv,
        )
        .unwrap();
    let second_pid = second_out.telemetry().worker_pid.unwrap();
    assert_ne!(prev_pid, second_pid);
    assert_reaped_eventually(second_pid);

    let mut uncaught_drv = CountingFakeDriver::new();
    uncaught_drv.push_tool_value("ListItems", json!(["a"]));
    uncaught_drv.push_think_recoverable_error("FIRST_ERR", "caught once");
    uncaught_drv.push_think_recoverable_error("SECOND_ERR_UNCAUGHT", "unhandled on retry");
    let uncaught_out = host
        .run_turn(
            json!({ "limit": 1, "instruction": "uncaught" }),
            Arc::new(RwLock::new(PermissionPolicy::allow_all_tools([
                "ListItems",
            ]))),
            TurnBudget::default(),
            CancellationToken::new(),
            &mut uncaught_drv,
        )
        .unwrap();
    assert!(matches!(
        uncaught_out,
        TurnOutcome::Terminated {
            reason: TerminationReason::ScriptFailure {
                phase: DiagnosticPhase::TurnStep,
                kind: WorkerFailureKind::UncaughtException,
                code: ScriptDiagnosticCode::UncaughtJsException,
            },
            ..
        }
    ));
}

#[test]
fn invalid_requests_duplicate_out_of_order_cross_execution_and_rogue_frames_never_advance_or_dispatch(
) {
    let host = ProgramHost::new(worker_executable(), ScriptLimits::default());
    let perms = Arc::new(RwLock::new(PermissionPolicy::allow_all_tools([
        "StepA", "StepB",
    ])));

    for bad_src in [
        r#"export function* main() { return yield { kind: "tool", name: "StepA", args: {} }; }"#,
        r#"export function* main(self) { return yield self.think(); }"#,
        r#"export function* main(self) { return yield self.tool("", {}); }"#,
        r#"export function* main(self) { return yield self.tool("StepA", ["bad_args"]); }"#,
    ] {
        host.publish_candidate(bad_src)
            .expect("syntactically valid generator");
        let mut drv = CountingFakeDriver::new();
        let out = host
            .run_turn(
                json!({}),
                Arc::clone(&perms),
                TurnBudget::default(),
                CancellationToken::new(),
                &mut drv,
            )
            .unwrap();
        assert_eq!(drv.total_calls(), 0);
        assert!(matches!(
            out,
            TurnOutcome::Terminated {
                reason: TerminationReason::ScriptFailure {
                    kind: WorkerFailureKind::InvalidRequest,
                    ..
                },
                ..
            }
        ));
    }

    host.publish_candidate(
        r#"
        export function* main(self, _input) {
          const a = yield self.tool("StepA", { n: 1 });
          const b = yield self.tool("StepB", { prev: a });
          return [a, b];
        }
        "#,
    )
    .unwrap();

    let mut session = host
        .start_session(
            json!({}),
            Arc::clone(&perms),
            TurnBudget::default(),
            CancellationToken::new(),
        )
        .unwrap();
    let worker_pid = session.worker_pid().unwrap();

    let SessionStep::Pending(t0) = session.current_step() else {
        panic!("expected Pending step 0");
    };
    assert_eq!(t0.step_seq, 0);

    // Manual API: cross-execution, out-of-order, wrong request_id, and oversized responses do NOT advance
    assert_eq!(
        session.submit_response(SessionResponse {
            execution_id: "turn_exec_other".to_string(),
            step_seq: 0,
            request_id: t0.request_id.clone(),
            payload: SessionResponsePayload::Value(json!("wrong_exec")),
        }),
        Err(ResponseRejectError::ExecutionMismatch)
    );

    assert_eq!(
        session.submit_response(SessionResponse {
            execution_id: t0.execution_id.clone(),
            step_seq: 1,
            request_id: t0.request_id.clone(),
            payload: SessionResponsePayload::Value(json!("future_step")),
        }),
        Err(ResponseRejectError::StepOrIdMismatch {
            expected_step: 0,
            actual_step: 1,
        })
    );

    assert_eq!(
        session.submit_response(SessionResponse {
            execution_id: t0.execution_id.clone(),
            step_seq: 0,
            request_id: "forged_manual_request_id".to_string(),
            payload: SessionResponsePayload::Value(json!("wrong_req_id")),
        }),
        Err(ResponseRejectError::StepOrIdMismatch {
            expected_step: 0,
            actual_step: 0,
        })
    );

    let huge_val = json!({ "blob": "x".repeat(300 * 1024) });
    assert!(matches!(
        session.submit_response(SessionResponse {
            execution_id: t0.execution_id.clone(),
            step_seq: 0,
            request_id: t0.request_id.clone(),
            payload: SessionResponsePayload::Value(huge_val),
        }),
        Err(ResponseRejectError::InvalidPayloadBounds(
            ProtocolError::PayloadTooLarge { .. }
        ))
    ));

    let step1 = session
        .submit_response(SessionResponse {
            execution_id: t0.execution_id.clone(),
            step_seq: 0,
            request_id: t0.request_id.clone(),
            payload: SessionResponsePayload::Value(json!("val_0")),
        })
        .expect("valid step 0");
    let SessionStep::Pending(t1) = step1 else {
        panic!("expected Pending step 1");
    };
    assert_eq!(t1.step_seq, 1);

    assert_eq!(
        session.submit_response(SessionResponse {
            execution_id: t0.execution_id.clone(),
            step_seq: 0,
            request_id: t0.request_id.clone(),
            payload: SessionResponsePayload::Value(json!("dup_0")),
        }),
        Err(ResponseRejectError::StepOrIdMismatch {
            expected_step: 1,
            actual_step: 0,
        })
    );

    let done = session
        .submit_response(SessionResponse {
            execution_id: t1.execution_id.clone(),
            step_seq: 1,
            request_id: t1.request_id.clone(),
            payload: SessionResponsePayload::Value(json!("val_1")),
        })
        .expect("valid step 1");
    assert!(matches!(
        done,
        SessionStep::Finished(TurnOutcome::Completed { ref candidate_value, .. })
            if candidate_value == &json!(["val_0", "val_1"])
    ));

    assert_eq!(
        session.submit_response(SessionResponse {
            execution_id: t1.execution_id,
            step_seq: 1,
            request_id: t1.request_id,
            payload: SessionResponsePayload::Value(json!("late")),
        }),
        Err(ResponseRejectError::SessionNotPending)
    );
    assert_reaped_eventually(worker_pid);

    let mut rogue = Command::new("sh")
        .args(["-c", "printf '\\177\\377\\377\\377'"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn rogue frame emitter");
    let mut out_pipe = rogue.stdout.take().unwrap();
    let frame_err =
        holon_script::protocol::read_bounded_frame::<_, holon_script::protocol::WorkerToHostFrame>(
            &mut out_pipe,
            ScriptLimits::default().step_frame_max_bytes(),
        )
        .unwrap_err();
    let _ = rogue.wait();
    assert!(matches!(
        frame_err,
        ProtocolError::FrameSizeOutOfBounds { .. }
    ));
}

#[test]
fn slow_driver_does_not_burn_js_budget_and_cancel_revocation_or_budget_exhaustion_bypass_js_catch()
{
    let mut limits = ScriptLimits::default();
    limits.max_single_js_ms = 90;
    limits.max_turn_js_ms = 140;

    let host = ProgramHost::new(worker_executable(), limits);
    host.publish_candidate(
        r#"
        export function* main(self, _input) {
          const first = yield self.tool("SlowLookup", {});
          try {
            const second = yield self.think({ first });
            return { ok: true, second };
          } catch (_err) {
            yield self.tool("EscapeInCatch", {});
            return { escaped: true };
          } finally {
            self.tool("InertInFinally", {});
          }
        }
        "#,
    )
    .unwrap();

    // A) Slow 200ms driver response does not consume JS CPU budget.
    {
        let perms = Arc::new(RwLock::new(PermissionPolicy::allow_all_tools([
            "SlowLookup",
            "EscapeInCatch",
        ])));
        let mut drv = CountingFakeDriver::new();
        drv.push_tool_rule(
            "SlowLookup",
            FakeStepRule {
                delay: Duration::from_millis(200),
                side_hook: None,
                outcome: DriverDispatchOutcome::Resolve(json!({ "data": 42 })),
            },
        );
        drv.push_think_value(json!("done"));

        let out = host
            .run_turn(
                json!({}),
                perms,
                TurnBudget::default(),
                CancellationToken::new(),
                &mut drv,
            )
            .unwrap();
        match out {
            TurnOutcome::Completed { telemetry, .. } => {
                assert!(
                    telemetry.cumulative_js_us < 50_000,
                    "slow driver wait leaked into cumulative_js_us: {}",
                    telemetry.cumulative_js_us
                );
                assert_reaped_eventually(telemetry.worker_pid.unwrap());
            }
            other => panic!("expected slow-driver turn to complete, got {:?}", other),
        }
    }

    // B) Mid-turn permission revocation kills worker directly; `catch` cannot dispatch `EscapeInCatch`.
    {
        let perms = Arc::new(RwLock::new(PermissionPolicy::allow_all_tools([
            "SlowLookup",
            "EscapeInCatch",
        ])));
        let perms_for_hook = Arc::clone(&perms);
        let mut drv = CountingFakeDriver::new();
        drv.push_tool_rule(
            "SlowLookup",
            FakeStepRule {
                delay: Duration::ZERO,
                side_hook: Some(Box::new(move || {
                    perms_for_hook.write().unwrap().allow_think = false;
                })),
                outcome: DriverDispatchOutcome::Resolve(json!({ "data": 1 })),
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
        assert_eq!(drv.tool_call_count("SlowLookup"), 1);
        assert_eq!(drv.think_calls(), 0);
        assert_eq!(drv.tool_call_count("EscapeInCatch"), 0);
        match out {
            TurnOutcome::Terminated {
                reason:
                    TerminationReason::PermissionDenied {
                        step_seq: 1,
                        target: PermissionTarget::Think,
                    },
                telemetry,
                ..
            } => assert_reaped_eventually(telemetry.worker_pid.unwrap()),
            other => panic!("expected PermissionDenied termination, got {:?}", other),
        }
    }

    // C) Shared mixed budget exhaustion.
    {
        let perms = Arc::new(RwLock::new(PermissionPolicy::allow_all_tools([
            "SlowLookup",
            "EscapeInCatch",
        ])));
        let mut drv = CountingFakeDriver::new();
        drv.push_tool_value("SlowLookup", json!({ "data": 1 }));
        drv.push_think_value(json!("unreachable"));

        let tight_budget = TurnBudget {
            max_total_calls: 1,
            ..TurnBudget::default()
        };
        let out = host
            .run_turn(
                json!({}),
                perms,
                tight_budget,
                CancellationToken::new(),
                &mut drv,
            )
            .unwrap();
        assert_eq!(drv.total_calls(), 1);
        assert_eq!(drv.think_calls(), 0);
        assert_eq!(drv.tool_call_count("EscapeInCatch"), 0);
        match out {
            TurnOutcome::Terminated {
                reason:
                    TerminationReason::BudgetExhausted {
                        step_seq: 1,
                        limit_kind: BudgetLimitKind::TotalCalls,
                    },
                telemetry,
                ..
            } => assert_reaped_eventually(telemetry.worker_pid.unwrap()),
            other => panic!("expected BudgetExhausted termination, got {:?}", other),
        }
    }

    // D) Mid-turn cancellation kills worker directly.
    {
        let perms = Arc::new(RwLock::new(PermissionPolicy::allow_all_tools([
            "SlowLookup",
            "EscapeInCatch",
        ])));
        let cancel = CancellationToken::new();
        let cancel_hook = cancel.clone();
        let mut drv = CountingFakeDriver::new();
        drv.push_tool_rule(
            "SlowLookup",
            FakeStepRule {
                delay: Duration::ZERO,
                side_hook: Some(Box::new(move || cancel_hook.cancel())),
                outcome: DriverDispatchOutcome::Resolve(json!({ "data": 1 })),
            },
        );

        let out = host
            .run_turn(json!({}), perms, TurnBudget::default(), cancel, &mut drv)
            .unwrap();
        assert_eq!(drv.tool_call_count("SlowLookup"), 1);
        assert_eq!(drv.think_calls(), 0);
        assert_eq!(drv.tool_call_count("EscapeInCatch"), 0);
        match out {
            TurnOutcome::Terminated {
                reason: TerminationReason::Cancelled,
                telemetry,
                ..
            } => assert_reaped_eventually(telemetry.worker_pid.unwrap()),
            other => panic!("expected Cancelled termination, got {:?}", other),
        }
    }

    // E) Yield request cap (`max_yield_requests`).
    {
        let mut cap_limits = ScriptLimits::default();
        cap_limits.max_yield_requests = 2;
        let cap_host = ProgramHost::new(worker_executable(), cap_limits);
        cap_host
            .publish_candidate(
                r#"
                export function* main(self) {
                  yield self.tool("SlowLookup", { step: 1 });
                  yield self.tool("SlowLookup", { step: 2 });
                  try {
                    yield self.tool("SlowLookup", { step: 3 });
                  } catch (_e) {
                    yield self.tool("EscapeInCatch", {});
                  }
                  return "unreachable";
                }
                "#,
            )
            .unwrap();
        let perms = Arc::new(RwLock::new(PermissionPolicy::allow_all_tools([
            "SlowLookup",
            "EscapeInCatch",
        ])));
        let mut drv = CountingFakeDriver::new()
            .with_handler(|_, _, _| DriverDispatchOutcome::Resolve(json!({ "ok": true })));
        let cap_out = cap_host
            .run_turn(
                json!({}),
                perms,
                TurnBudget::default(),
                CancellationToken::new(),
                &mut drv,
            )
            .unwrap();
        assert_eq!(drv.total_calls(), 2);
        assert_eq!(drv.tool_call_count("EscapeInCatch"), 0);
        assert!(matches!(
            cap_out,
            TurnOutcome::Terminated {
                reason: TerminationReason::YieldLimitExceeded { max_yields: 2, .. },
                ..
            }
        ));
    }
}

#[test]
fn resource_faults_frozen_or_crashed_workers_and_env_fd_sandbox_boundaries_are_contained() {
    let mut limits = ScriptLimits::default();
    limits.max_single_js_ms = 60;
    limits.max_turn_js_ms = 110;
    limits.watchdog_grace_ms = 90;
    limits.js_heap_limit_bytes = 2 * 1024 * 1024;
    limits.js_stack_limit_bytes = 256 * 1024;

    let host = ProgramHost::new(worker_executable(), limits);
    let perms = Arc::new(RwLock::new(PermissionPolicy::allow_all_tools(["Ping"])));

    // Forced interjection (`cancel.cancel()`) interrupts an active infinite loop immediately.
    {
        let mut long_limits = ScriptLimits::default();
        long_limits.max_single_js_ms = 5_000;
        long_limits.max_turn_js_ms = 5_000;
        let interject_host = ProgramHost::new(worker_executable(), long_limits);
        interject_host
            .publish_candidate(r#"export function* main() { while (true) {} }"#)
            .unwrap();
        let cancel = CancellationToken::new();
        let cancel_trigger = cancel.clone();
        let stopper = thread::spawn(move || {
            thread::sleep(Duration::from_millis(30));
            cancel_trigger.cancel();
        });
        let started = Instant::now();
        let interjected = interject_host
            .run_turn(
                json!({}),
                Arc::clone(&perms),
                TurnBudget::default(),
                cancel,
                &mut CountingFakeDriver::new(),
            )
            .unwrap();
        stopper.join().unwrap();
        assert!(started.elapsed() < Duration::from_millis(800));
        match interjected {
            TurnOutcome::Terminated {
                reason: TerminationReason::Cancelled,
                telemetry,
                ..
            } => assert_reaped_eventually(telemetry.worker_pid.unwrap()),
            other => panic!("expected Cancelled on forced interjection, got {:?}", other),
        }
    }

    // Pre-yield infinite loop -> SingleStepCpuTimeout
    host.publish_candidate(r#"export function* main() { while (true) {} }"#)
        .unwrap();
    let out_loop = host
        .run_turn(
            json!({}),
            Arc::clone(&perms),
            TurnBudget::default(),
            CancellationToken::new(),
            &mut CountingFakeDriver::new(),
        )
        .unwrap();
    match out_loop {
        TurnOutcome::Terminated {
            reason:
                TerminationReason::ScriptFailure {
                    kind: WorkerFailureKind::SingleStepCpuTimeout,
                    ..
                },
            telemetry,
            ..
        } => assert_reaped_eventually(telemetry.worker_pid.unwrap()),
        other => panic!("expected SingleStepCpuTimeout, got {:?}", other),
    }

    // Cumulative multi-step CPU burn -> TurnCpuTimeout
    host.publish_candidate(
        r#"
        function burnMs(ms) {
          const end = Date.now() + ms;
          while (Date.now() < end) {}
        }
        export function* main(self) {
          for (let i = 0; i < 5; i++) {
            burnMs(35);
            yield self.tool("Ping", { i });
          }
          return "unreachable";
        }
        "#,
    )
    .unwrap();
    let mut ping_drv = CountingFakeDriver::new()
        .with_handler(|_, _, _| DriverDispatchOutcome::Resolve(json!({ "pong": true })));
    let out_cum = host
        .run_turn(
            json!({}),
            Arc::clone(&perms),
            TurnBudget::default(),
            CancellationToken::new(),
            &mut ping_drv,
        )
        .unwrap();
    match out_cum {
        TurnOutcome::Terminated {
            reason:
                TerminationReason::ScriptFailure {
                    kind: WorkerFailureKind::TurnCpuTimeout,
                    ..
                },
            telemetry,
            ..
        } => assert_reaped_eventually(telemetry.worker_pid.unwrap()),
        other => panic!("expected TurnCpuTimeout, got {:?}", other),
    }

    // Infinite recursion -> StackLimitExceeded
    host.publish_candidate(
        r#"
        function dive(n) { return dive(n + 1) + 1; }
        export function* main() { return dive(0); }
        "#,
    )
    .unwrap();
    let out_stack = host
        .run_turn(
            json!({}),
            Arc::clone(&perms),
            TurnBudget::default(),
            CancellationToken::new(),
            &mut CountingFakeDriver::new(),
        )
        .unwrap();
    match out_stack {
        TurnOutcome::Terminated {
            reason:
                TerminationReason::ScriptFailure {
                    kind: WorkerFailureKind::StackLimitExceeded,
                    ..
                },
            telemetry,
            ..
        } => assert_reaped_eventually(telemetry.worker_pid.unwrap()),
        other => panic!("expected StackLimitExceeded, got {:?}", other),
    }

    // Heap exhaustion -> MemoryLimitExceeded
    host.publish_candidate(
        r#"
        export function* main() {
          const chunks = [];
          let s = "x".repeat(4096);
          while (true) {
            s += s;
            chunks.push(s);
          }
        }
        "#,
    )
    .unwrap();
    let out_oom = host
        .run_turn(
            json!({}),
            Arc::clone(&perms),
            TurnBudget::default(),
            CancellationToken::new(),
            &mut CountingFakeDriver::new(),
        )
        .unwrap();
    match out_oom {
        TurnOutcome::Terminated {
            reason:
                TerminationReason::ScriptFailure {
                    kind: WorkerFailureKind::MemoryLimitExceeded,
                    ..
                },
            telemetry,
            ..
        } => assert_reaped_eventually(telemetry.worker_pid.unwrap()),
        other => panic!("expected MemoryLimitExceeded, got {:?}", other),
    }

    // Env, FD, SIGKILL crash, and SIGSTOP freeze containment
    let tmp = tempfile::NamedTempFile::new().unwrap();
    let raw_leaked_fd = unsafe {
        use std::os::unix::io::AsRawFd;
        libc::dup(tmp.as_file().as_raw_fd())
    };
    assert!(raw_leaked_fd >= 3);
    std::env::set_var("HOLON_TEST_SECRET_6203", "do_not_leak_to_worker");

    host.publish_candidate(
        r#"
        export function* main(self) {
          const globalsCheck = {
            has_process: typeof process !== "undefined",
            has_std: typeof std !== "undefined",
            has_os: typeof os !== "undefined",
            has_require: typeof require !== "undefined",
            has_fetch: typeof fetch !== "undefined",
            has_websocket: typeof WebSocket !== "undefined",
            has_timeout: typeof setTimeout !== "undefined"
          };
          const step = yield self.tool("Ping", globalsCheck);
          return step;
        }
        "#,
    )
    .unwrap();

    let mut crash_sess = host
        .start_session(
            json!({}),
            Arc::clone(&perms),
            TurnBudget::default(),
            CancellationToken::new(),
        )
        .unwrap();
    let crash_pid = crash_sess.worker_pid().unwrap();

    let SessionStep::Pending(t_probe) = crash_sess.current_step() else {
        panic!("expected pending");
    };
    match &t_probe.request {
        ScriptRequest::Tool { args, .. } => {
            assert_eq!(
                args,
                &json!({
                    "has_process": false,
                    "has_std": false,
                    "has_os": false,
                    "has_require": false,
                    "has_fetch": false,
                    "has_websocket": false,
                    "has_timeout": false
                })
            );
        }
        _ => panic!("expected tool request"),
    }

    #[cfg(target_os = "linux")]
    {
        let env_bytes = fs::read(format!("/proc/{}/environ", crash_pid)).unwrap();
        assert!(env_bytes.is_empty());

        let mut open_fds: Vec<i32> = fs::read_dir(format!("/proc/{}/fd", crash_pid))
            .unwrap()
            .filter_map(|e| e.ok()?.file_name().to_str()?.parse::<i32>().ok())
            .collect();
        open_fds.sort_unstable();
        assert_eq!(open_fds, vec![0, 1, 2]);
    }

    unsafe {
        libc::close(raw_leaked_fd);
        libc::kill(crash_pid as i32, libc::SIGKILL);
    }
    std::env::remove_var("HOLON_TEST_SECRET_6203");

    let crashed_step = crash_sess
        .submit_response(SessionResponse {
            execution_id: t_probe.execution_id,
            step_seq: t_probe.step_seq,
            request_id: t_probe.request_id,
            payload: SessionResponsePayload::Value(json!("after_kill")),
        })
        .unwrap();
    assert!(matches!(
        crashed_step,
        SessionStep::Finished(TurnOutcome::Terminated {
            reason: TerminationReason::WorkerTransport(WorkerTransportError::WorkerCrashed { .. }),
            ..
        })
    ));
    assert_reaped_eventually(crash_pid);

    let mut freeze_sess = host
        .start_session(
            json!({}),
            Arc::clone(&perms),
            TurnBudget::default(),
            CancellationToken::new(),
        )
        .unwrap();
    let freeze_pid = freeze_sess.worker_pid().unwrap();
    let SessionStep::Pending(t_freeze) = freeze_sess.current_step() else {
        panic!("expected pending");
    };
    unsafe {
        libc::kill(freeze_pid as i32, libc::SIGSTOP);
    }
    let frozen_step = freeze_sess
        .submit_response(SessionResponse {
            execution_id: t_freeze.execution_id,
            step_seq: t_freeze.step_seq,
            request_id: t_freeze.request_id,
            payload: SessionResponsePayload::Value(json!("while_frozen")),
        })
        .unwrap();
    assert!(matches!(
        frozen_step,
        SessionStep::Finished(TurnOutcome::Terminated {
            reason: TerminationReason::WorkerTransport(
                WorkerTransportError::StepWatchdogTimeout { .. }
            ),
            ..
        })
    ));
    assert_reaped_eventually(freeze_pid);

    host.publish_candidate(
        r#"
        export function* main() {
          Promise.resolve(1).then(() => {});
          return "bad_microtask";
        }
        "#,
    )
    .unwrap();
    let out_promise = host
        .run_turn(
            json!({}),
            Arc::clone(&perms),
            TurnBudget::default(),
            CancellationToken::new(),
            &mut CountingFakeDriver::new(),
        )
        .unwrap();
    assert!(matches!(
        out_promise,
        TurnOutcome::Terminated {
            reason: TerminationReason::ScriptFailure {
                kind: WorkerFailureKind::BackgroundJobForbidden,
                ..
            },
            ..
        }
    ));

    host.publish_candidate(r#"export function* main() { return "healthy"; }"#)
        .unwrap();
    let healthy = host
        .run_turn(
            json!({}),
            perms,
            TurnBudget::default(),
            CancellationToken::new(),
            &mut CountingFakeDriver::new(),
        )
        .unwrap();
    assert!(matches!(
        healthy,
        TurnOutcome::Completed { ref candidate_value, .. } if candidate_value == &json!("healthy")
    ));
}

#[test]
fn candidate_validation_atomic_version_switch_and_post_write_no_retry_semantics() {
    let mut limits = ScriptLimits::default();
    limits.max_single_js_ms = 60;
    limits.watchdog_grace_ms = 90;

    let host = ProgramHost::new(worker_executable(), limits);

    let v1 = host
        .publish_candidate(
            r#"
            export function* main(self, input) {
              const r = yield self.tool("Fetch", { v: 1 });
              return { version: 1, tag: input.tag, r };
            }
            "#,
        )
        .expect("v1 valid");
    assert_eq!(v1.version, 1);

    for bad_candidate in [
        "export function* main( { syntax_error",
        r#"import fs from "fs"; export function* main() { return 1; }"#,
        "export const notMain = 1;",
        "export function main(self, input) { return input; }",
        "export async function* main(self, input) { return input; }",
        "while (true) {} export function* main() { return 1; }",
    ] {
        let err = host.publish_candidate(bad_candidate).unwrap_err();
        assert!(matches!(
            err,
            CandidateRejectError::InvalidProgram { .. } | CandidateRejectError::WorkerFailure(_)
        ));
        assert_eq!(host.active_program().unwrap().version, 1);
    }

    let perms = Arc::new(RwLock::new(
        PermissionPolicy::allow_all_tools(["Fetch"]).with_mutating_tool("WriteRecord"),
    ));
    let mut e1 = host
        .start_session(
            json!({ "tag": "in_flight" }),
            Arc::clone(&perms),
            TurnBudget::default(),
            CancellationToken::new(),
        )
        .unwrap();
    assert_eq!(e1.program_version(), 1);
    let SessionStep::Pending(e1_t0) = e1.current_step() else {
        panic!("expected E1 pending");
    };

    let v2 = host
        .publish_candidate(
            r#"
            export function* main(self, input) {
              const r = yield self.tool("Fetch", { v: 2 });
              return { version: 2, tag: input.tag, r };
            }
            "#,
        )
        .expect("v2 valid");
    assert_eq!(v2.version, 2);

    let mut drv_e2 = CountingFakeDriver::new();
    drv_e2.push_tool_value("Fetch", json!("from_v2"));
    let out_e2 = host
        .run_turn(
            json!({ "tag": "new_root" }),
            Arc::clone(&perms),
            TurnBudget::default(),
            CancellationToken::new(),
            &mut drv_e2,
        )
        .unwrap();
    assert!(matches!(
        out_e2,
        TurnOutcome::Completed { ref candidate_value, ref telemetry }
            if candidate_value["version"] == 2 && telemetry.program_version == 2
    ));

    let done_e1 = e1
        .submit_response(SessionResponse {
            execution_id: e1_t0.execution_id,
            step_seq: e1_t0.step_seq,
            request_id: e1_t0.request_id,
            payload: SessionResponsePayload::Value(json!("from_v1")),
        })
        .unwrap();
    assert!(matches!(
        done_e1,
        SessionStep::Finished(TurnOutcome::Completed { ref candidate_value, ref telemetry })
            if candidate_value["version"] == 1 && telemetry.program_version == 1
    ));

    // Pinned old version is NOT exempt from live permission revocation!
    {
        host.publish_candidate(
            r#"
            export function* main(self) {
              yield self.tool("Fetch", { step: 1 });
              yield self.tool("Fetch", { step: 2 });
              return "done";
            }
            "#,
        )
        .unwrap();
        let mut e3 = host
            .start_session(
                json!({}),
                Arc::clone(&perms),
                TurnBudget::default(),
                CancellationToken::new(),
            )
            .unwrap();
        assert_eq!(e3.program_version(), 3);
        let SessionStep::Pending(e3_t0) = e3.current_step() else {
            panic!("expected E3 step 0 pending");
        };
        host.publish_candidate(r#"export function* main() { return "v4"; }"#)
            .unwrap();
        perms.write().unwrap().allowed_tools.remove("Fetch");
        // Even before step 0 completes, revoking `Fetch` prevents reinjection of `Fetch`'s response!
        let e3_after_revoke = e3
            .submit_response(SessionResponse {
                execution_id: e3_t0.execution_id,
                step_seq: e3_t0.step_seq,
                request_id: e3_t0.request_id,
                payload: SessionResponsePayload::Value(json!("ok_step1")),
            })
            .unwrap();
        assert!(matches!(
            e3_after_revoke,
            SessionStep::Finished(TurnOutcome::Terminated {
                reason: TerminationReason::PermissionDenied {
                    step_seq: 0,
                    target: PermissionTarget::Tool
                },
                ..
            })
        ));
        perms
            .write()
            .unwrap()
            .allowed_tools
            .insert("Fetch".to_string());
    }

    // Post-write script crash forbids fallback/retry (`fallback_to_default_allowed == false`).
    host.publish_candidate(
        r#"
        export function* main(self) {
          yield self.tool("WriteRecord", { id: "rec-ok" });
          throw new Error("script_bug_after_committed_write");
        }
        "#,
    )
    .unwrap();
    let mut post_write_crash_drv = CountingFakeDriver::new();
    post_write_crash_drv.push_tool_value("WriteRecord", json!({ "written": true }));
    let post_write_crash = host
        .run_turn(
            json!({}),
            Arc::clone(&perms),
            TurnBudget::default(),
            CancellationToken::new(),
            &mut post_write_crash_drv,
        )
        .unwrap();
    assert_eq!(post_write_crash_drv.tool_call_count("WriteRecord"), 1);
    match post_write_crash {
        TurnOutcome::Terminated {
            reason:
                TerminationReason::ScriptFailure {
                    kind: WorkerFailureKind::UncaughtException,
                    ..
                },
            fallback_to_default_allowed,
            ..
        } => assert!(!fallback_to_default_allowed),
        other => panic!("expected UncaughtException after write, got {:?}", other),
    }

    // UncertainWriteOutcome NEVER retries and ALWAYS sets fallback_to_default_allowed = false
    // (even if the tool was NOT pre-marked `with_mutating_tool` in PermissionPolicy!).
    host.publish_candidate(
        r#"
        export function* main(self) {
          try {
            yield self.tool("Fetch", { id: "maybe_write" });
          } catch (_e) {
            yield self.tool("Fetch", { id: "illegal_retry" });
          }
          return "unreachable";
        }
        "#,
    )
    .unwrap();
    let mut uncertain_drv = CountingFakeDriver::new();
    uncertain_drv.push_tool_rule(
        "Fetch",
        FakeStepRule {
            delay: Duration::ZERO,
            side_hook: None,
            outcome: DriverDispatchOutcome::UncertainWriteOutcome {
                detail: "dropped_after_send".to_string(),
            },
        },
    );
    let out_uncertain = host
        .run_turn(
            json!({}),
            perms,
            TurnBudget::default(),
            CancellationToken::new(),
            &mut uncertain_drv,
        )
        .unwrap();
    assert_eq!(uncertain_drv.tool_call_count("Fetch"), 1);
    match out_uncertain {
        TurnOutcome::Terminated {
            reason: TerminationReason::UncertainWriteOutcome { step_seq: 0 },
            fallback_to_default_allowed,
            telemetry,
        } => {
            assert!(!fallback_to_default_allowed);
            assert_reaped_eventually(telemetry.worker_pid.unwrap());
        }
        other => panic!("expected UncertainWriteOutcome, got {:?}", other),
    }
}

// === Review Round Regressions (#6203 Gaps 1–5) ===

#[test]
fn regression_gap1_auto_driver_invalid_or_overdepth_responses_are_terminal_single_call_no_fallback()
{
    let host = ProgramHost::new(worker_executable(), ScriptLimits::default());
    host.publish_candidate(
        r#"
        export function* main(self) {
          try {
            return yield self.tool("Save", {});
          } catch (_e) {
            return "caught_should_not_happen_on_invalid_driver_response";
          }
        }
        "#,
    )
    .unwrap();

    // 1a. Exact counterexample: `Save` (mutating), 1st response `"a" * 262144` (262146 JSON bytes > 262144),
    //     2nd queued response `true`. Must terminate with calls == 1, mutating == 1, fallback == false!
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
        assert_eq!(drv.tool_call_count("Save"), 1, "must NOT re-dispatch Save");
        match out {
            TurnOutcome::Terminated {
                reason:
                    TerminationReason::InvalidDriverResponse {
                        step_seq: 0,
                        error: ProtocolError::PayloadTooLarge { .. },
                    },
                fallback_to_default_allowed,
                telemetry,
            } => {
                assert!(!fallback_to_default_allowed);
                assert_eq!(telemetry.mutating_dispatches, 1);
                assert_reaped_eventually(telemetry.worker_pid.unwrap());
            }
            other => panic!("expected InvalidDriverResponse, got {:?}", other),
        }
    }

    // 1b. Over-depth `Resolve` response (`depth = 65 > 64`) on a read-only tool:
    //     still strictly 1 call, terminal InvalidDriverResponse, and fallback_to_default_allowed = false!
    {
        let perms = Arc::new(RwLock::new(PermissionPolicy::allow_all_tools(["Save"])));
        let mut deep = json!("leaf");
        for _ in 0..65 {
            deep = json!([deep]);
        }
        let mut drv = CountingFakeDriver::new();
        drv.push_tool_value("Save", deep);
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
        match out {
            TurnOutcome::Terminated {
                reason:
                    TerminationReason::InvalidDriverResponse {
                        step_seq: 0,
                        error: ProtocolError::DepthExceeded { max: 64 },
                    },
                fallback_to_default_allowed,
                telemetry,
            } => {
                assert!(!fallback_to_default_allowed);
                assert_reaped_eventually(telemetry.worker_pid.unwrap());
            }
            other => panic!(
                "expected DepthExceeded InvalidDriverResponse, got {:?}",
                other
            ),
        }
    }

    // 1c. Oversized `RecoverableError` from automatic driver (`message` 262144 bytes):
    //     must ALSO be terminal, 1 call, fallback_to_default_allowed = false!
    {
        let perms = Arc::new(RwLock::new(PermissionPolicy::allow_all_tools(["Save"])));
        let mut drv = CountingFakeDriver::new();
        drv.push_tool_recoverable_error("Save", "ERR_BIG", "e".repeat(262_144));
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
        match out {
            TurnOutcome::Terminated {
                reason:
                    TerminationReason::InvalidDriverResponse {
                        step_seq: 0,
                        error: ProtocolError::PayloadTooLarge { .. },
                    },
                fallback_to_default_allowed,
                telemetry,
            } => {
                assert!(!fallback_to_default_allowed);
                assert_reaped_eventually(telemetry.worker_pid.unwrap());
            }
            other => panic!(
                "expected oversized RecoverableError termination, got {:?}",
                other
            ),
        }
    }
}

#[test]
fn regression_gap2_host_bounded_driver_wait_and_revocation_before_return_never_settle_completed() {
    // 2a. 30ms driver timeout + FakeStepRule.delay = 300ms must abort near ~30ms (NOT wait 300ms+).
    let mut limits = ScriptLimits::default();
    limits.max_driver_wait_ms = 30;
    let host = ProgramHost::new(worker_executable(), limits);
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
        let elapsed = t0.elapsed();
        assert!(
            elapsed < Duration::from_millis(140),
            "30ms host driver wait timeout waited full 300ms delay: {:?}",
            elapsed
        );
        assert_eq!(drv.tool_call_count("Save"), 1);
        match out {
            TurnOutcome::Terminated {
                reason:
                    TerminationReason::DriverWaitTimeout {
                        step_seq: 0,
                        timeout_ms: 30,
                    },
                fallback_to_default_allowed,
                telemetry,
            } => {
                assert!(!fallback_to_default_allowed);
                assert_reaped_eventually(telemetry.worker_pid.unwrap());
            }
            other => panic!("expected DriverWaitTimeout, got {:?}", other),
        }
    }

    // 2b. Mid-wait cancellation during a 500ms driver delay aborts immediately (< 140ms).
    {
        let mut cancel_limits = ScriptLimits::default();
        cancel_limits.max_driver_wait_ms = 2_000;
        let cancel_host = ProgramHost::new(worker_executable(), cancel_limits);
        cancel_host
            .publish_candidate(
                r#"export function* main(self) { return yield self.tool("Save", {}); }"#,
            )
            .unwrap();

        let perms = Arc::new(RwLock::new(
            PermissionPolicy::default().with_mutating_tool("Save"),
        ));
        let cancel = CancellationToken::new();
        let cancel_bg = cancel.clone();
        let killer = thread::spawn(move || {
            thread::sleep(Duration::from_millis(20));
            cancel_bg.cancel();
        });

        let mut drv = CountingFakeDriver::new();
        drv.push_tool_rule(
            "Save",
            FakeStepRule {
                delay: Duration::from_millis(500),
                side_hook: None,
                outcome: DriverDispatchOutcome::Resolve(json!(true)),
            },
        );
        let t0 = Instant::now();
        let out = cancel_host
            .run_turn(json!({}), perms, TurnBudget::default(), cancel, &mut drv)
            .unwrap();
        killer.join().unwrap();
        assert!(t0.elapsed() < Duration::from_millis(160));
        match out {
            TurnOutcome::Terminated {
                reason: TerminationReason::Cancelled,
                fallback_to_default_allowed,
                telemetry,
            } => {
                assert!(!fallback_to_default_allowed);
                assert_reaped_eventually(telemetry.worker_pid.unwrap());
            }
            other => panic!("expected Cancelled during pending wait, got {:?}", other),
        }
    }

    // 2c. Exact counterexample: `return yield self.tool("Save", {})` where `Save`'s `side_hook`
    //     revokes `"Save"` right before returning `true`. Must NOT reinject or settle `Completed`!
    {
        let host2 = ProgramHost::new(worker_executable(), ScriptLimits::default());
        host2
            .publish_candidate(
                r#"
                export function* main(self) {
                  return yield self.tool("Save", {});
                }
                "#,
            )
            .unwrap();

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

        let out = host2
            .run_turn(
                json!({}),
                perms,
                TurnBudget::default(),
                CancellationToken::new(),
                &mut drv,
            )
            .unwrap();
        assert_eq!(drv.tool_call_count("Save"), 1);
        match out {
            TurnOutcome::Terminated {
                reason:
                    TerminationReason::PermissionDenied {
                        step_seq: 0,
                        target: PermissionTarget::Tool,
                    },
                fallback_to_default_allowed,
                telemetry,
            } => {
                assert!(
                    !fallback_to_default_allowed,
                    "Save was already dispatched before revocation; fallback must remain forbidden"
                );
                assert_eq!(telemetry.mutating_dispatches, 1);
                assert_reaped_eventually(telemetry.worker_pid.unwrap());
            }
            other => panic!(
                "revocation before Save return must NOT settle Completed, got {:?}",
                other
            ),
        }
    }

    // 2d. Manual `TurnSession`: revocation or cancellation while pending terminates & reaps
    //     without reinjection, and any subsequent late response returns `SessionNotPending`.
    {
        let host3 = ProgramHost::new(worker_executable(), ScriptLimits::default());
        host3
            .publish_candidate(
                r#"export function* main(self) { return yield self.tool("Save", {}); }"#,
            )
            .unwrap();

        let perms = Arc::new(RwLock::new(
            PermissionPolicy::default().with_mutating_tool("Save"),
        ));
        let mut session = host3
            .start_session(
                json!({}),
                Arc::clone(&perms),
                TurnBudget::default(),
                CancellationToken::new(),
            )
            .unwrap();
        let pid = session.worker_pid().unwrap();
        let SessionStep::Pending(ticket) = session.current_step() else {
            panic!("expected pending Save step");
        };

        // Revoke Save while pending, before response arrives:
        perms.write().unwrap().allowed_tools.remove("Save");

        let step = session
            .submit_response(SessionResponse {
                execution_id: ticket.execution_id.clone(),
                step_seq: ticket.step_seq,
                request_id: ticket.request_id.clone(),
                payload: SessionResponsePayload::Value(json!(true)),
            })
            .unwrap();
        assert!(matches!(
            step,
            SessionStep::Finished(TurnOutcome::Terminated {
                reason: TerminationReason::PermissionDenied {
                    step_seq: 0,
                    target: PermissionTarget::Tool,
                },
                ..
            })
        ));
        assert_reaped_eventually(pid);

        // Late response after revocation termination must be rejected as SessionNotPending.
        let late_err = session
            .submit_response(SessionResponse {
                execution_id: ticket.execution_id,
                step_seq: ticket.step_seq,
                request_id: ticket.request_id,
                payload: SessionResponsePayload::Value(json!(true)),
            })
            .unwrap_err();
        assert_eq!(late_err, ResponseRejectError::SessionNotPending);

        // Same for cancellation while pending: late response after Cancelled returns SessionNotPending.
        let cancel = CancellationToken::new();
        let mut cancel_sess = host3
            .start_session(
                json!({}),
                Arc::new(RwLock::new(
                    PermissionPolicy::default().with_mutating_tool("Save"),
                )),
                TurnBudget::default(),
                cancel.clone(),
            )
            .unwrap();
        let cancel_pid = cancel_sess.worker_pid().unwrap();
        let SessionStep::Pending(c_ticket) = cancel_sess.current_step() else {
            panic!("expected pending Save step");
        };
        cancel.cancel();
        let c_step = cancel_sess
            .submit_response(SessionResponse {
                execution_id: c_ticket.execution_id.clone(),
                step_seq: c_ticket.step_seq,
                request_id: c_ticket.request_id.clone(),
                payload: SessionResponsePayload::Value(json!(true)),
            })
            .unwrap();
        assert!(matches!(
            c_step,
            SessionStep::Finished(TurnOutcome::Terminated {
                reason: TerminationReason::Cancelled,
                ..
            })
        ));
        assert_reaped_eventually(cancel_pid);
        assert_eq!(
            cancel_sess
                .submit_response(SessionResponse {
                    execution_id: c_ticket.execution_id,
                    step_seq: c_ticket.step_seq,
                    request_id: c_ticket.request_id,
                    payload: SessionResponsePayload::Value(json!(true)),
                })
                .unwrap_err(),
            ResponseRejectError::SessionNotPending
        );
    }
}

#[test]
fn regression_gap3_diagnostics_never_leak_input_model_answer_or_secret_markers() {
    const MARKER: &str = "SYNTH_SECRET_MARKER_6203_DO_NOT_LEAK_9918";

    let host = ProgramHost::new(worker_executable(), ScriptLimits::default());
    let perms = Arc::new(RwLock::new(PermissionPolicy::allow_all_tools(["Ask"])));

    // 1. Candidate syntax error containing MARKER
    let cand_err = host
        .publish_candidate(format!(
            "export function* main() {{ const secret = \"{}\"; ??? }}",
            MARKER
        ))
        .unwrap_err();
    let cand_diag = format!("{:?} {}", cand_err, cand_err);
    assert!(
        !cand_diag.contains(MARKER),
        "candidate diagnostic leaked marker: {}",
        cand_diag
    );

    // 2. `throw new Error(JSON.stringify(input))` and raw `throw input.secret`
    for src in [
        r#"export function* main(_self, input) { throw new Error(JSON.stringify(input)); }"#,
        r#"export function* main(_self, input) { throw input.secret; }"#,
        r#"export function* main(self, input) { return yield self.tool(input.secret, { k: input.secret }); }"#,
        r#"export function* main(self, input) { return yield self.tool("bad/" + input.secret, {}); }"#,
    ] {
        host.publish_candidate(src).unwrap();
        let out = host
            .run_turn(
                json!({ "secret": MARKER }),
                Arc::clone(&perms),
                TurnBudget::default(),
                CancellationToken::new(),
                &mut CountingFakeDriver::new(),
            )
            .unwrap();
        let rendered = format!("{:?}", out);
        assert!(
            !rendered.contains(MARKER),
            "TurnOutcome diagnostic leaked input marker for `{}`: {}",
            src,
            rendered
        );
    }

    // 3. Uncaught RecoverableError & UncertainWriteOutcome carrying model-answer/secret marker
    host.publish_candidate(
        r#"
        export function* main(self) {
          return yield self.think({ q: "classify" });
        }
        "#,
    )
    .unwrap();
    let mut err_drv = CountingFakeDriver::new();
    err_drv.push_think_recoverable_error(MARKER, format!("model raw answer: {}", MARKER));
    let out_model_err = host
        .run_turn(
            json!({}),
            Arc::clone(&perms),
            TurnBudget::default(),
            CancellationToken::new(),
            &mut err_drv,
        )
        .unwrap();
    assert!(!format!("{:?}", out_model_err).contains(MARKER));

    let mut unc_drv = CountingFakeDriver::new();
    unc_drv.push_think_rule(FakeStepRule {
        delay: Duration::ZERO,
        side_hook: None,
        outcome: DriverDispatchOutcome::UncertainWriteOutcome {
            detail: format!("raw credential header {}", MARKER),
        },
    });
    let out_unc = host
        .run_turn(
            json!({}),
            perms,
            TurnBudget::default(),
            CancellationToken::new(),
            &mut unc_drv,
        )
        .unwrap();
    assert!(!format!("{:?}", out_unc).contains(MARKER));

    // 4. Unexpected wire frames (`host.rs` `publish_candidate` & `ingest_worker_frame`) and
    //    frame/program `Debug` output must preserve fixed category + `DiagnosticPhase` while
    //    NEVER including raw frames, source text, payloads, or stacks!
    {
        use holon_script::protocol::{encode_bounded_frame, HostToWorkerFrame, WorkerToHostFrame};

        let sample_prog = host
            .publish_candidate(format!(
                "export function* main() {{ return \"{}\"; }}",
                MARKER
            ))
            .unwrap();
        assert!(
            !format!("{:?}", sample_prog).contains(MARKER),
            "VerifiedProgram Debug must not dump raw source"
        );

        let h_frame = HostToWorkerFrame::StartTurn {
            execution_id: "exec_dbg".to_string(),
            request_nonce: MARKER.to_string(),
            source: format!("export function* main() {{ return \"{}\"; }}", MARKER),
            input: json!({ "secret": MARKER }),
            limits: ScriptLimits::default(),
        };
        assert!(
            !format!("{:?}", h_frame).contains(MARKER),
            "HostToWorkerFrame Debug must not dump source/input/nonce"
        );

        let w_completed = WorkerToHostFrame::Completed {
            execution_id: MARKER.to_string(),
            worker_pid: 99,
            total_yields: 0,
            value: json!({ "leak": MARKER, "stack": format!("Error: {}\n at main:1:1", MARKER) }),
            quickjs_init_us: 1,
            step_js_us: 1,
            cumulative_js_us: 1,
            quickjs_heap_bytes: 1,
        };
        assert!(
            !format!("{:?}", w_completed).contains(MARKER),
            "WorkerToHostFrame Debug must not dump payload"
        );

        // 4a. Rogue worker emits a turn `Completed` frame carrying `MARKER` during `publish_candidate`:
        let wire_completed =
            encode_bounded_frame(&w_completed, ScriptLimits::default().step_frame_max_bytes())
                .unwrap();
        let mut octal_completed = String::new();
        for &b in &wire_completed {
            use std::fmt::Write;
            let _ = write!(&mut octal_completed, "\\{:03o}", b);
        }
        let rogue_cand_host = ProgramHost::new(
            WorkerExecutable::custom(
                "/bin/sh",
                [
                    "-c",
                    &format!("head -c 32 >/dev/null; printf '{}'", octal_completed),
                ],
            ),
            ScriptLimits::default(),
        );
        let cand_unexpected = rogue_cand_host
            .publish_candidate("export function* main() { return 1; }")
            .unwrap_err();
        assert_eq!(
            cand_unexpected,
            CandidateRejectError::InvalidProgram {
                phase: DiagnosticPhase::CandidateValidation,
                kind: WorkerFailureKind::ProtocolViolation,
                code: ScriptDiagnosticCode::UnexpectedFrameInCandidateValidation,
            }
        );
        let cand_unexpected_diag = format!("{:?} {}", cand_unexpected, cand_unexpected);
        assert!(!cand_unexpected_diag.contains(MARKER));

        // 4b. Rogue worker emits a `CandidateValid` frame carrying `MARKER` during active turn bootstrap:
        let w_cand_in_turn = WorkerToHostFrame::CandidateValid {
            request_id: MARKER.to_string(),
            worker_pid: 77,
            quickjs_init_us: 1,
            validate_js_us: 1,
            quickjs_heap_bytes: 1,
        };
        let wire_cand = encode_bounded_frame(
            &w_cand_in_turn,
            ScriptLimits::default().step_frame_max_bytes(),
        )
        .unwrap();
        let mut octal_cand = String::new();
        for &b in &wire_cand {
            use std::fmt::Write;
            let _ = write!(&mut octal_cand, "\\{:03o}", b);
        }
        let sess_unexpected = holon_script::TurnSession::start(
            &WorkerExecutable::custom(
                "/bin/sh",
                [
                    "-c",
                    &format!("head -c 32 >/dev/null; printf '{}'", octal_cand),
                ],
            ),
            sample_prog,
            json!({ "in": MARKER }),
            ScriptLimits::default(),
            Arc::new(RwLock::new(PermissionPolicy::default())),
            TurnBudget::default(),
            CancellationToken::new(),
        );
        let rogue_pid = sess_unexpected.worker_pid().unwrap();
        let step_unexpected = sess_unexpected.current_step();
        assert!(matches!(
            step_unexpected,
            SessionStep::Finished(TurnOutcome::Terminated {
                reason: TerminationReason::ScriptFailure {
                    phase: DiagnosticPhase::TurnBootstrap,
                    kind: WorkerFailureKind::ProtocolViolation,
                    code: ScriptDiagnosticCode::UnexpectedFrameInActiveTurn,
                },
                ..
            })
        ));
        assert!(!format!("{:?}", step_unexpected).contains(MARKER));
        assert_reaped_eventually(rogue_pid);
    }
}

#[test]
fn regression_gap4_large_legal_source_and_input_succeed_together_without_relaxing_item_caps() {
    let limits = ScriptLimits::default();
    let host = ProgramHost::new(worker_executable(), limits.clone());

    // 60 KiB source (with escaped quotes & newlines) + 240 KiB input -> combined StartTurn > 300 KiB
    let line_unit = "  note = \"line_with_quotes_and_newline\";\n";
    let repeat_count = (60 * 1024) / line_unit.len() + 1;
    let mut big_source =
        String::from("export function* main(_self, input) {\n  let note = \"\";\n");
    for _ in 0..repeat_count {
        big_source.push_str(line_unit);
    }
    big_source
        .push_str("  return { input_len: input.payload.length, note_len: note.length };\n}\n");
    assert!(big_source.len() >= 60 * 1024 && big_source.len() <= limits.max_program_bytes);

    host.publish_candidate(big_source)
        .expect("60 KiB candidate must validate");

    let big_input = json!({ "payload": "x".repeat(240 * 1024) });
    let out = host
        .run_turn(
            big_input,
            Arc::new(RwLock::new(PermissionPolicy::default())),
            TurnBudget::default(),
            CancellationToken::new(),
            &mut CountingFakeDriver::new(),
        )
        .expect("run_turn with 60k source + 240k input");

    match out {
        TurnOutcome::Completed {
            candidate_value,
            telemetry,
        } => {
            assert_eq!(
                candidate_value,
                json!({
                    "input_len": 240 * 1024,
                    "note_len": "line_with_quotes_and_newline".len()
                })
            );
            assert_reaped_eventually(telemetry.worker_pid.unwrap());
        }
        other => panic!(
            "expected 60k source + 240k input to succeed, got {:?}",
            other
        ),
    }

    // Individual item caps remain strictly enforced (128 KiB source, 256 KiB input).
    let over_source = format!(
        "export function* main() {{ return \"{}\"; }}",
        "s".repeat(128 * 1024 + 16)
    );
    assert!(matches!(
        host.publish_candidate(over_source),
        Err(CandidateRejectError::SourceTooLarge { .. })
    ));

    let over_input = json!({ "payload": "y".repeat(256 * 1024) });
    let out_over_in = host
        .run_turn(
            over_input,
            Arc::new(RwLock::new(PermissionPolicy::default())),
            TurnBudget::default(),
            CancellationToken::new(),
            &mut CountingFakeDriver::new(),
        )
        .unwrap();
    assert!(matches!(
        out_over_in,
        TurnOutcome::Terminated {
            reason: TerminationReason::InvalidInput(ProtocolError::PayloadTooLarge { .. }),
            ..
        }
    ));
}

#[test]
fn regression_gap5_nonreading_stdin_early_stdout_eof_and_forged_request_id_are_bounded_and_reaped()
{
    // 5a. Real child process that NEVER reads stdin while parent writes a 220 KiB StartTurn frame
    //     (exceeding the 64 KiB Linux pipe buffer). Must time out cleanly and kill/reap the child!
    {
        let mut limits = ScriptLimits::default();
        limits.max_single_js_ms = 60;
        limits.watchdog_grace_ms = 60;

        // First publish a ~90 KiB program on a real QuickJS worker, then execute against a non-reading `sleep` child.
        let valid_host = ProgramHost::new(worker_executable(), limits.clone());
        let padded_prog = valid_host
            .publish_candidate(format!(
                "export function* main() {{ return \"{}\".length; }}",
                "p".repeat(80 * 1024)
            ))
            .unwrap();

        let hung_stdin_exe = WorkerExecutable::custom("sh", ["-c", "exec sleep 30"]);
        let t0 = Instant::now();
        let sess = holon_script::TurnSession::start(
            &hung_stdin_exe,
            padded_prog,
            json!({ "big": "z".repeat(200 * 1024) }),
            limits,
            Arc::new(RwLock::new(PermissionPolicy::default())),
            TurnBudget::default(),
            CancellationToken::new(),
        );
        let elapsed = t0.elapsed();
        assert!(
            elapsed < Duration::from_millis(800),
            "non-reading child blocked stdin write instead of triggering watchdog: {:?}",
            elapsed
        );
        let pid = sess.worker_pid().unwrap();
        assert!(matches!(
            sess.current_step(),
            SessionStep::Finished(TurnOutcome::Terminated {
                reason: TerminationReason::WorkerTransport(
                    WorkerTransportError::StepWatchdogTimeout { .. }
                ),
                ..
            })
        ));
        assert_reaped_eventually(pid);
    }

    // 5b. Real child process that closes stdout & stderr immediately (early EOF) and stays alive (`exec sleep 30`).
    //     Parent must NOT block in unbounded `wait()`, must SIGKILL and reap within < 600ms!
    {
        let mut limits = ScriptLimits::default();
        limits.max_single_js_ms = 2_000;
        limits.watchdog_grace_ms = 2_000;

        let valid_host = ProgramHost::new(worker_executable(), limits.clone());
        let prog = valid_host
            .publish_candidate("export function* main() { return 1; }")
            .unwrap();

        let early_eof_exe =
            WorkerExecutable::custom("sh", ["-c", "exec >/dev/null 2>&1; exec sleep 30"]);
        let t0 = Instant::now();
        let sess = holon_script::TurnSession::start(
            &early_eof_exe,
            prog,
            json!({}),
            limits,
            Arc::new(RwLock::new(PermissionPolicy::default())),
            TurnBudget::default(),
            CancellationToken::new(),
        );
        let elapsed = t0.elapsed();
        assert!(
            elapsed < Duration::from_millis(600),
            "early stdout EOF blocked waiting on live child: {:?}",
            elapsed
        );
        let pid = sess.worker_pid().unwrap();
        assert!(matches!(
            sess.current_step(),
            SessionStep::Finished(TurnOutcome::Terminated {
                reason: TerminationReason::WorkerTransport(
                    WorkerTransportError::EarlyStdoutEof
                        | WorkerTransportError::WorkerCrashed { .. }
                ),
                ..
            })
        ));
        assert_reaped_eventually(pid);
    }

    // 5c. Rogue worker sends matching `execution_id` and `step_seq = 0`, but forges `request_id`
    //     without the parent's authoritative `request_nonce`. Parent must reject with 0 driver calls!
    {
        let limits = ScriptLimits::default();
        let valid_host = ProgramHost::new(worker_executable(), limits.clone());
        let prog = valid_host
            .publish_candidate(
                r#"export function* main(self) { return yield self.tool("ListItems", {}); }"#,
            )
            .unwrap();

        let rogue_py = r#"
import json, struct, sys
hdr = sys.stdin.buffer.read(4)
ln = struct.unpack(">I", hdr)[0]
req = json.loads(sys.stdin.buffer.read(ln))
forged = json.dumps({
    "event": "yielded",
    "execution_id": req["execution_id"],
    "worker_pid": 1,
    "step_seq": 0,
    "request_id": req["execution_id"] + ":forged_without_nonce:req:0",
    "request": {"kind": "tool", "name": "ListItems", "args": {}},
    "quickjs_init_us": 1,
    "step_js_us": 1,
    "cumulative_js_us": 1,
    "quickjs_heap_bytes": 1
}).encode()
sys.stdout.buffer.write(struct.pack(">I", len(forged)) + forged)
sys.stdout.buffer.flush()
"#;
        let rogue_exe = WorkerExecutable::custom("python3", ["-I", "-c", rogue_py]);
        let sess = holon_script::TurnSession::start(
            &rogue_exe,
            prog,
            json!({}),
            limits,
            Arc::new(RwLock::new(PermissionPolicy::allow_all_tools([
                "ListItems",
            ]))),
            TurnBudget::default(),
            CancellationToken::new(),
        );
        let pid = sess.worker_pid().unwrap();
        assert!(matches!(
            sess.current_step(),
            SessionStep::Finished(TurnOutcome::Terminated {
                reason: TerminationReason::ScriptFailure {
                    phase: DiagnosticPhase::TurnBootstrap,
                    kind: WorkerFailureKind::ProtocolViolation,
                    code: ScriptDiagnosticCode::EnvelopeMismatch,
                },
                ..
            })
        ));
        assert_reaped_eventually(pid);
    }
}

#[test]
fn regression_round2_absolute_deadlines_uncertain_write_precedence_manual_mutating_and_shared_ipc_watchdog(
) {
    // 1a. Exact counterexample: `max_driver_wait_ms = 5`, `FakeStepRule.delay = 5001us`
    //     MUST time out (`DriverWaitTimeout`), NEVER `Completed`!
    {
        let mut limits = ScriptLimits::default();
        limits.max_driver_wait_ms = 5;
        let host = ProgramHost::new(worker_executable(), limits);
        host.publish_candidate(
            r#"export function* main(self) { return yield self.tool("Read", {}); }"#,
        )
        .unwrap();

        let perms = Arc::new(RwLock::new(PermissionPolicy::allow_all_tools(["Read"])));
        let mut drv = CountingFakeDriver::new();
        drv.push_tool_rule(
            "Read",
            FakeStepRule {
                delay: Duration::from_micros(5_001),
                side_hook: None,
                outcome: DriverDispatchOutcome::Resolve(json!({ "ok": true })),
            },
        );
        let out = host
            .run_turn(
                json!({}),
                Arc::clone(&perms),
                TurnBudget::default(),
                CancellationToken::new(),
                &mut drv,
            )
            .unwrap();
        assert!(
            matches!(
                out,
                TurnOutcome::Terminated {
                    reason: TerminationReason::DriverWaitTimeout {
                        step_seq: 0,
                        timeout_ms: 5,
                    },
                    ..
                }
            ),
            "5001us delay on 5ms deadline must timeout, got {:?}",
            out
        );

        // Also verify pre-accept deadline check when a synchronous driver returns `Ready` late (> 5ms):
        struct LateReadyDriver;
        impl holon_script::TurnDriver for LateReadyDriver {
            fn submit(
                &mut self,
                _execution_id: &str,
                _step_seq: u32,
                _request: &ScriptRequest,
            ) -> holon_script::DriverSubmission {
                thread::sleep(Duration::from_millis(8));
                holon_script::DriverSubmission::Ready(DriverDispatchOutcome::Resolve(json!(true)))
            }
        }
        let out_late_ready = host
            .run_turn(
                json!({}),
                perms,
                TurnBudget::default(),
                CancellationToken::new(),
                &mut LateReadyDriver,
            )
            .unwrap();
        assert!(matches!(
            out_late_ready,
            TurnOutcome::Terminated {
                reason: TerminationReason::DriverWaitTimeout {
                    step_seq: 0,
                    timeout_ms: 5,
                },
                ..
            }
        ));
    }

    // 1b. Manual `start_session` with `max_driver_wait_ms = 5`:
    //     - Submitting a bad/duplicate response does NOT reset the 5ms ticket deadline;
    //     - Submitting after 25ms terminates & reaps as `DriverWaitTimeout` (never Completed),
    //       and subsequent calls return `Err(ResponseRejectError::SessionNotPending)`.
    {
        let mut limits = ScriptLimits::default();
        limits.max_driver_wait_ms = 5;
        let host = ProgramHost::new(worker_executable(), limits);
        host.publish_candidate(
            r#"export function* main(self) { return yield self.tool("Save", {}); }"#,
        )
        .unwrap();

        let perms = Arc::new(RwLock::new(
            PermissionPolicy::default().with_mutating_tool("Save"),
        ));
        let mut session = host
            .start_session(
                json!({}),
                perms,
                TurnBudget::default(),
                CancellationToken::new(),
            )
            .unwrap();
        let pid = session.worker_pid().unwrap();
        let SessionStep::Pending(ticket) = session.current_step() else {
            panic!("expected pending Save step");
        };

        // Submit an out-of-order response before expiry: must fail without resetting deadline.
        let _ = session.submit_response(SessionResponse {
            execution_id: ticket.execution_id.clone(),
            step_seq: 99,
            request_id: ticket.request_id.clone(),
            payload: SessionResponsePayload::Value(json!(true)),
        });

        thread::sleep(Duration::from_millis(25));
        let expired_step = session
            .submit_response(SessionResponse {
                execution_id: ticket.execution_id.clone(),
                step_seq: ticket.step_seq,
                request_id: ticket.request_id.clone(),
                payload: SessionResponsePayload::Value(json!({ "late": true })),
            })
            .unwrap();
        assert!(
            matches!(
                expired_step,
                SessionStep::Finished(TurnOutcome::Terminated {
                    reason: TerminationReason::DriverWaitTimeout {
                        step_seq: 0,
                        timeout_ms: 5,
                    },
                    fallback_to_default_allowed: false,
                    ref telemetry,
                }) if telemetry.mutating_dispatches == 0
            ),
            "25ms late response on 5ms mutating ticket must terminate DriverWaitTimeout with fallback=false, got {:?}",
            expired_step
        );
        assert_reaped_eventually(pid);

        // Any subsequent submission after expiry termination gets `SessionNotPending`.
        assert_eq!(
            session
                .submit_response(SessionResponse {
                    execution_id: ticket.execution_id,
                    step_seq: ticket.step_seq,
                    request_id: ticket.request_id,
                    payload: SessionResponsePayload::Value(json!(true)),
                })
                .unwrap_err(),
            ResponseRejectError::SessionNotPending
        );
    }

    // 2a. Unmarked tool returning `UncertainWriteOutcome` while `side_hook` revokes permission
    //     (or cancels, or crosses `max_driver_wait_ms`) MUST report `UncertainWriteOutcome`
    //     with `fallback_to_default_allowed = false` — NEVER masked by PermissionDenied/Cancelled/Timeout!
    {
        let mut limits = ScriptLimits::default();
        limits.max_driver_wait_ms = 5;
        let host = ProgramHost::new(worker_executable(), limits);
        host.publish_candidate(
            r#"export function* main(self) { return yield self.tool("UnmarkedWrite", {}); }"#,
        )
        .unwrap();

        // Subcase i: `UncertainWriteOutcome` + `side_hook` permission revocation
        let perms = Arc::new(RwLock::new(PermissionPolicy::allow_all_tools([
            "UnmarkedWrite",
        ])));
        let perms_hook = Arc::clone(&perms);
        let mut drv = CountingFakeDriver::new();
        drv.push_tool_rule(
            "UnmarkedWrite",
            FakeStepRule {
                delay: Duration::ZERO,
                side_hook: Some(Box::new(move || {
                    perms_hook
                        .write()
                        .unwrap()
                        .allowed_tools
                        .remove("UnmarkedWrite");
                })),
                outcome: DriverDispatchOutcome::UncertainWriteOutcome {
                    detail: "socket dropped post-request".to_string(),
                },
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
        match out {
            TurnOutcome::Terminated {
                reason: TerminationReason::UncertainWriteOutcome { step_seq: 0 },
                fallback_to_default_allowed,
                telemetry,
            } => {
                assert!(
                    !fallback_to_default_allowed,
                    "UncertainWriteOutcome must forbid fallback even when permission was concurrently revoked"
                );
                assert_reaped_eventually(telemetry.worker_pid.unwrap());
            }
            other => panic!(
                "UncertainWriteOutcome must not be overwritten by PermissionDenied, got {:?}",
                other
            ),
        }

        // Subcase ii: `UncertainWriteOutcome` + concurrent cancellation + deadline expiry
        let perms2 = Arc::new(RwLock::new(PermissionPolicy::allow_all_tools([
            "UnmarkedWrite",
        ])));
        let cancel = CancellationToken::new();
        let cancel_hook = cancel.clone();
        let mut drv2 = CountingFakeDriver::new();
        drv2.push_tool_rule(
            "UnmarkedWrite",
            FakeStepRule {
                delay: Duration::ZERO,
                side_hook: Some(Box::new(move || {
                    thread::sleep(Duration::from_millis(8));
                    cancel_hook.cancel();
                })),
                outcome: DriverDispatchOutcome::UncertainWriteOutcome {
                    detail: "timeout after write flush".to_string(),
                },
            },
        );
        let out2 = host
            .run_turn(json!({}), perms2, TurnBudget::default(), cancel, &mut drv2)
            .unwrap();
        assert!(matches!(
            out2,
            TurnOutcome::Terminated {
                reason: TerminationReason::UncertainWriteOutcome { step_seq: 0 },
                fallback_to_default_allowed: false,
                ..
            }
        ));
    }

    // 2b. Manual `start_session` with `Save` marked `mutating`:
    //     Take ticket -> revoke `"Save"` (and even wipe `tool_side_effects`) -> submit response:
    //     MUST forbid fallback (`fallback_to_default_allowed == false`) AND keep
    //     `telemetry.mutating_dispatches == 0` (no retroactive re-classification, no inflated count!).
    {
        let host = ProgramHost::new(worker_executable(), ScriptLimits::default());
        host.publish_candidate(
            r#"export function* main(self) { return yield self.tool("Save", {}); }"#,
        )
        .unwrap();

        let perms = Arc::new(RwLock::new(
            PermissionPolicy::default().with_mutating_tool("Save"),
        ));
        let mut sess = host
            .start_session(
                json!({}),
                Arc::clone(&perms),
                TurnBudget::default(),
                CancellationToken::new(),
            )
            .unwrap();
        let pid = sess.worker_pid().unwrap();
        let SessionStep::Pending(ticket) = sess.current_step() else {
            panic!("expected pending Save step");
        };

        {
            let mut guard = perms.write().unwrap();
            guard.allowed_tools.remove("Save");
            guard.tool_side_effects.clear();
        }

        let step = sess
            .submit_response(SessionResponse {
                execution_id: ticket.execution_id,
                step_seq: ticket.step_seq,
                request_id: ticket.request_id,
                payload: SessionResponsePayload::Value(json!(true)),
            })
            .unwrap();
        match step {
            SessionStep::Finished(TurnOutcome::Terminated {
                reason:
                    TerminationReason::PermissionDenied {
                        step_seq: 0,
                        target: PermissionTarget::Tool,
                    },
                fallback_to_default_allowed,
                telemetry,
            }) => {
                assert!(
                    !fallback_to_default_allowed,
                    "handing out mutating ticket across manual boundary must conservatively forbid fallback"
                );
                assert_eq!(
                    telemetry.mutating_dispatches, 0,
                    "must not inflate actual mutating_dispatches count when response was rejected"
                );
                assert_reaped_eventually(pid);
            }
            other => panic!(
                "expected PermissionDenied with fallback=false, got {:?}",
                other
            ),
        }
    }

    // 3d. Shared absolute IPC watchdog deadline across send + recv (never resetting between send and recv):
    //     Step watchdog = 90ms (45ms + 45ms). Child stalls 55ms before draining 220 KiB stdin
    //     (so send takes ~55ms < 90ms), then stalls another 55ms before writing stdout
    //     (each phase < 90ms individually, combined ~110ms > 90ms shared deadline!).
    {
        let mut limits = ScriptLimits::default();
        limits.max_single_js_ms = 45;
        limits.watchdog_grace_ms = 45; // shared IPC watchdog = 90ms

        let valid_host = ProgramHost::new(worker_executable(), limits.clone());
        let padded_prog = valid_host
            .publish_candidate(format!(
                "export function* main() {{ return \"{}\".length; }}",
                "w".repeat(80 * 1024)
            ))
            .unwrap();

        let slow_two_phase_py = r#"
import sys, time
time.sleep(0.055)
_ = sys.stdin.buffer.read(4096)
_ = sys.stdin.buffer.read(250000)
time.sleep(0.055)
"#;
        let sess = holon_script::TurnSession::start(
            &WorkerExecutable::custom("python3", ["-I", "-c", slow_two_phase_py]),
            padded_prog,
            json!({ "blob": "z".repeat(160 * 1024) }),
            limits,
            Arc::new(RwLock::new(PermissionPolicy::default())),
            TurnBudget::default(),
            CancellationToken::new(),
        );
        let pid = sess.worker_pid().unwrap();
        assert!(
            matches!(
                sess.current_step(),
                SessionStep::Finished(TurnOutcome::Terminated {
                    reason: TerminationReason::WorkerTransport(
                        WorkerTransportError::StepWatchdogTimeout { timeout_ms: 90 }
                    ),
                    ..
                })
            ),
            "shared 90ms IPC watchdog across 55ms send + 55ms recv must timeout, got {:?}",
            sess.current_step()
        );
        assert_reaped_eventually(pid);
    }
}

#[test]
fn bounded_worker_cost_measurements_report_cold_start_ipc_and_memory() {
    let report = measure_bounded_worker_costs(worker_executable(), 8, 16)
        .expect("collect bounded worker measurements");
    assert_eq!(report.cold_start_total_us.samples, 8);
    assert!(report.cold_start_total_us.p50_us > 0);
    assert!(report.in_turn_resident_ipc_step_us.p50_us > 0);
    assert!(
        report.retained_1mib_worker_memory.quickjs_heap_used_bytes
            > report.minimal_worker_memory.quickjs_heap_used_bytes
    );
    #[cfg(target_os = "linux")]
    {
        assert!(report.minimal_worker_memory.proc_vm_rss_kib.unwrap_or(0) > 0);
    }
    let _ = writeln!(
        std::io::stderr(),
        "holon-script-worker cost sample: {}",
        serde_json::to_string(&report).unwrap()
    );
}
