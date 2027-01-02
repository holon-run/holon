use holon_script::{
    measure_bounded_worker_costs, probe_pid_state, CancellationToken, CandidateRejectError,
    CountingFakeDriver, DriverDispatchOutcome, FakeStepRule, PermissionPolicy, ProcessAliveState,
    ProgramHost, ProtocolError, RecordedCallKind, ResponseRejectError, ScriptLimits, ScriptRequest,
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
    let deadline = Instant::now() + Duration::from_millis(500);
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
          // Constructing think/tool descriptors without `yield` must produce zero dispatches.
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
        // Module-level counter proves the module is evaluated ONCE per turn (no cross-step replay).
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

    // Second turn spawns a fresh Worker PID (no permanent per-agent daemon worker).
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
    assert_ne!(
        prev_pid, second_pid,
        "each turn must use an isolated fresh worker process and reap on finish"
    );
    assert_reaped_eventually(second_pid);

    // Uncaught recoverable error ends the execution as UncaughtException.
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
                kind: WorkerFailureKind::UncaughtException,
                ..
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

    // 1. Raw yield (not self.think / self.tool) triggers zero driver calls.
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
        assert_eq!(
            drv.total_calls(),
            0,
            "invalid request must never reach driver"
        );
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

    // 2. Duplicate, stale, out-of-order, cross-execution, and oversized responses on TurnSession.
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

    // Cross-execution response rejected
    assert!(matches!(
        session.submit_response(SessionResponse {
            execution_id: "turn_exec_other".to_string(),
            step_seq: 0,
            request_id: t0.request_id.clone(),
            payload: SessionResponsePayload::Value(json!("wrong_exec")),
        }),
        Err(ResponseRejectError::ExecutionMismatch { .. })
    ));

    // Out-of-order future step rejected
    assert!(matches!(
        session.submit_response(SessionResponse {
            execution_id: t0.execution_id.clone(),
            step_seq: 1,
            request_id: t0.request_id.clone(),
            payload: SessionResponsePayload::Value(json!("future_step")),
        }),
        Err(ResponseRejectError::StepOrIdMismatch { .. })
    ));

    // Oversized response (> 256 KiB) rejected without advancing generator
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

    // Valid step 0 response advances live generator to step 1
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

    // Duplicate replay of step 0 response rejected while step 1 is pending!
    assert!(matches!(
        session.submit_response(SessionResponse {
            execution_id: t0.execution_id.clone(),
            step_seq: 0,
            request_id: t0.request_id.clone(),
            payload: SessionResponsePayload::Value(json!("dup_0")),
        }),
        Err(ResponseRejectError::StepOrIdMismatch { .. })
    ));

    // Valid step 1 response completes the turn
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

    // Late response after completion is rejected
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

    // 3. Rogue worker emitting an oversized frame header directly over stdout pipe is killed & rejected.
    let mut rogue = Command::new("sh")
        .args(["-c", "printf '\\177\\377\\377\\377'"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn rogue frame emitter");
    let mut out_pipe = rogue.stdout.take().unwrap();
    let frame_err = holon_script::protocol::read_bounded_frame::<
        _,
        holon_script::protocol::WorkerToHostFrame,
    >(&mut out_pipe, ScriptLimits::default().max_frame_bytes)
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
            // Must NEVER run on cancellation, permission revocation, or budget exhaustion!
            yield self.tool("EscapeInCatch", {});
            return { escaped: true };
          } finally {
            // Must NEVER dispatch on forced termination either!
            self.tool("InertInFinally", {});
          }
        }
        "#,
    )
    .unwrap();

    // A) Slow 200ms driver response exceeds both 90ms single-JS and 140ms turn-JS limits,
    //    yet succeeds because waiting on driver response consumes ZERO JS CPU budget.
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

    // B) Mid-turn permission revocation (`撤权`) kills worker directly; `catch` cannot dispatch `EscapeInCatch`.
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
                reason: TerminationReason::PermissionDenied { step_seq: 1, .. },
                telemetry,
                ..
            } => assert_reaped_eventually(telemetry.worker_pid.unwrap()),
            other => panic!("expected PermissionDenied termination, got {:?}", other),
        }
    }

    // C) Shared mixed budget exhaustion (`SlowLookup` consumes 1/1 shared call; `think` denied & uncatchable).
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
                reason: TerminationReason::BudgetExhausted { step_seq: 1, .. },
                telemetry,
                ..
            } => assert_reaped_eventually(telemetry.worker_pid.unwrap()),
            other => panic!("expected BudgetExhausted termination, got {:?}", other),
        }
    }

    // D) Mid-turn cancellation kills worker directly; `catch` cannot dispatch `EscapeInCatch`.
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

    // E) Yield request cap (`max_yield_requests`) & host driver wait timeout (`max_driver_wait_ms`).
    {
        let mut cap_limits = ScriptLimits::default();
        cap_limits.max_yield_requests = 2;
        cap_limits.max_driver_wait_ms = 40;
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
                Arc::clone(&perms),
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

        let mut slow_drv = CountingFakeDriver::new();
        slow_drv.push_tool_rule(
            "SlowLookup",
            FakeStepRule {
                delay: Duration::from_millis(85),
                side_hook: None,
                outcome: DriverDispatchOutcome::Resolve(json!({})),
            },
        );
        let wait_timeout_out = cap_host
            .run_turn(
                json!({}),
                perms,
                TurnBudget::default(),
                CancellationToken::new(),
                &mut slow_drv,
            )
            .unwrap();
        assert!(matches!(
            wait_timeout_out,
            TurnOutcome::Terminated {
                reason: TerminationReason::DriverWaitTimeout { .. },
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

    let host = ProgramHost::new(worker_executable(), limits.clone());
    let perms = Arc::new(RwLock::new(PermissionPolicy::allow_all_tools(["Ping"])));

    // 1b. Forced interjection (`cancel.cancel()`) interrupts an active infinite loop immediately
    //     without waiting for a multi-second JS CPU timeout.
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
        assert!(
            started.elapsed() < Duration::from_millis(800),
            "interjection should not wait for 5s JS timeout"
        );
        match interjected {
            TurnOutcome::Terminated {
                reason: TerminationReason::Cancelled,
                telemetry,
                ..
            } => assert_reaped_eventually(telemetry.worker_pid.unwrap()),
            other => panic!("expected Cancelled on forced interjection, got {:?}", other),
        }
    }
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

    // 2. Cumulative multi-step CPU burn (each step ~40ms < 60ms single limit, 4 steps > 110ms turn limit)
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

    // 3. Infinite recursion -> StackLimitExceeded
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

    // 4. Heap exhaustion -> MemoryLimitExceeded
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

    // 5. Frozen unresponsive worker (SIGSTOP) + Crashed worker (SIGKILL) + Env & FD isolation check!
    let tmp = tempfile::NamedTempFile::new().unwrap();
    let raw_leaked_fd = unsafe {
        use std::os::unix::io::AsRawFd;
        // `libc::dup` creates a descriptor WITHOUT `FD_CLOEXEC`!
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

    // 5a. Inspect live worker's `/proc/<pid>/environ` and `/proc/<pid>/fd`, then simulate sudden crash (`SIGKILL`)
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
        assert!(
            env_bytes.is_empty(),
            "worker /proc/environ must be empty, got {} bytes",
            env_bytes.len()
        );

        let mut open_fds: Vec<i32> = fs::read_dir(format!("/proc/{}/fd", crash_pid))
            .unwrap()
            .filter_map(|e| e.ok()?.file_name().to_str()?.parse::<i32>().ok())
            .collect();
        open_fds.sort_unstable();
        assert_eq!(
            open_fds,
            vec![0, 1, 2],
            "non-CLOEXEC parent fd {} leaked into worker: {:?}",
            raw_leaked_fd,
            open_fds
        );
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

    // 5b. Simulate completely frozen worker (`SIGSTOP`, bypassing user-space QuickJS interrupt) -> host watchdog SIGKILLs & reaps!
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

    // 5c. Background Promise microtask & dynamic import are rejected; healthy execution afterward still works!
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

    // Parent host remains healthy after all crashes/timeouts!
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

    // Publish valid v1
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

    // Invalid candidates: syntax error, static import, missing main, non-generator main, async generator, load infinite loop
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
        assert_eq!(
            host.active_program().unwrap().version,
            1,
            "failed candidate must not replace v1"
        );
    }

    // Start in-flight execution E1 on v1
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

    // Atomically switch host to v2 while E1 is suspended mid-turn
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

    // New execution E2 uses v2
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

    // In-flight E1 remains pinned to v1 and completes with v1 logic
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

    // Pinned old version is NOT exempt from live permission revocation (`版本固定不豁免撤权或强制停止`)!
    {
        let mut e_revoked = host
            .start_session(
                json!({ "tag": "pinned_revocation" }),
                Arc::clone(&perms),
                TurnBudget::default(),
                CancellationToken::new(),
            )
            .unwrap();
        assert_eq!(e_revoked.program_version(), 2);
        // Publish v3 containing two Fetch steps; start E3 on v3, then switch host to v4 and revoke `Fetch`!
        let _ = e_revoked.terminate_immediately(TerminationReason::Cancelled);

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
        // Switch active version to v4 AND revoke `Fetch` permission while E3@v3 is mid-flight
        host.publish_candidate(r#"export function* main() { return "v4"; }"#)
            .unwrap();
        perms.write().unwrap().allowed_tools.remove("Fetch");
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
                reason: TerminationReason::PermissionDenied { step_seq: 1, .. },
                ..
            })
        ));
        perms
            .write()
            .unwrap()
            .allowed_tools
            .insert("Fetch".to_string());
    }

    // Post-write script crash ALSO forbids fallback/retry (`fallback_to_default_allowed == false`)!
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
        } => assert!(
            !fallback_to_default_allowed,
            "must not allow fallback re-run once WriteRecord has been dispatched"
        ),
        other => panic!("expected UncaughtException after write, got {:?}", other),
    }
    host.publish_candidate(
        r#"
        export function* main(self, _input) {
          try {
            yield self.tool("WriteRecord", { id: "rec-1" });
          } catch (_e) {
            // Must NOT catch UncertainWriteOutcome and retry!
            yield self.tool("WriteRecord", { id: "rec-1-retry" });
          }
          return "unreachable";
        }
        "#,
    )
    .unwrap();

    let mut write_drv = CountingFakeDriver::new();
    write_drv.push_tool_rule(
        "WriteRecord",
        FakeStepRule {
            delay: Duration::ZERO,
            side_hook: None,
            outcome: DriverDispatchOutcome::UncertainWriteOutcome {
                detail: "transport dropped after request write".to_string(),
            },
        },
    );

    let out_uncertain = host
        .run_turn(
            json!({}),
            perms,
            TurnBudget::default(),
            CancellationToken::new(),
            &mut write_drv,
        )
        .unwrap();
    assert_eq!(
        write_drv.tool_call_count("WriteRecord"),
        1,
        "uncertain write must never be retried"
    );
    match out_uncertain {
        TurnOutcome::Terminated {
            reason: TerminationReason::UncertainWriteOutcome { ref tool_name, .. },
            fallback_to_default_allowed,
            telemetry,
        } => {
            assert_eq!(tool_name, "WriteRecord");
            assert!(
                !fallback_to_default_allowed,
                "fallback to default model must be forbidden after mutating dispatch"
            );
            assert_eq!(telemetry.mutating_dispatches, 1);
            assert_reaped_eventually(telemetry.worker_pid.unwrap());
        }
        other => panic!("expected UncertainWriteOutcome, got {:?}", other),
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
