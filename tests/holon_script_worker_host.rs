//! Integration verification that the primary `holon` binary executes its internal
//! `__holon-script-worker` subcommand as an isolated resident QuickJS Generator worker (#6203).

use holon_script::{
    measure_bounded_worker_costs, probe_pid_state, CancellationToken, CountingFakeDriver,
    PermissionPolicy, ProcessAliveState, ProgramHost, ScriptLimits, TerminationReason, TurnBudget,
    TurnOutcome, WorkerExecutable, WorkerFailureKind,
};
use serde_json::json;
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use std::thread;
use std::time::{Duration, Instant};

fn holon_worker_executable() -> WorkerExecutable {
    WorkerExecutable::holon_subcommand(PathBuf::from(env!("CARGO_BIN_EXE_holon")))
}

fn assert_reaped(pid: u32) {
    let deadline = Instant::now() + Duration::from_millis(500);
    while Instant::now() < deadline {
        if probe_pid_state(pid) == ProcessAliveState::NotPresent {
            return;
        }
        thread::sleep(Duration::from_millis(5));
    }
    panic!("holon worker child pid {} was not reaped", pid);
}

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
