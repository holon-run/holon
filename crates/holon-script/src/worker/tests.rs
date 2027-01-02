use super::{
    handle_resident_turn_loop_with_clock, handle_validate_candidate_with_clock, WorkerClock,
};
use crate::limits::ScriptLimits;
use crate::protocol::{
    encode_bounded_frame, expected_step_request_id, read_bounded_frame, HostToWorkerFrame,
    ScriptDiagnosticCode, WorkerFailureKind, WorkerToHostFrame,
};
use serde_json::json;
use std::collections::VecDeque;
use std::io::Cursor;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Deterministic monotonic test clock that keeps QuickJS un-interrupted during VM execution
/// so the VM returns `Ok(...)` normally, and then advances by an exact scripted duration
/// (and/or raises simulated interrupt flags) at `disarm`.
struct ScriptedStepClock {
    now_ns: AtomicU64,
    steps: Mutex<VecDeque<(Duration, bool, bool)>>,
}

impl ScriptedStepClock {
    fn from_durations<I>(durations: I) -> Arc<Self>
    where
        I: IntoIterator<Item = Duration>,
    {
        Arc::new(Self {
            now_ns: AtomicU64::new(1_000_000),
            steps: Mutex::new(durations.into_iter().map(|d| (d, false, false)).collect()),
        })
    }

    fn from_steps<I>(steps: I) -> Arc<Self>
    where
        I: IntoIterator<Item = (Duration, bool, bool)>,
    {
        Arc::new(Self {
            now_ns: AtomicU64::new(1_000_000),
            steps: Mutex::new(steps.into_iter().collect()),
        })
    }
}

impl WorkerClock for ScriptedStepClock {
    fn now_ns(&self) -> u64 {
        self.now_ns.load(Ordering::SeqCst)
    }

    fn on_disarm_now_ns(&self) -> u64 {
        let delta_ns = self
            .steps
            .lock()
            .unwrap()
            .pop_front()
            .map(|(d, _, _)| d.as_nanos() as u64)
            .unwrap_or(0);
        self.now_ns.fetch_add(delta_ns, Ordering::SeqCst) + delta_ns
    }

    fn simulate_post_step_interrupt_flags(&self) -> (bool, bool) {
        self.steps
            .lock()
            .unwrap()
            .front()
            .map(|&(_, s, t)| (s, t))
            .unwrap_or((false, false))
    }
}

fn decode_all_worker_frames(raw: &[u8], max_bytes: usize) -> Vec<WorkerToHostFrame> {
    let mut cursor = Cursor::new(raw);
    let mut out = Vec::new();
    while (cursor.position() as usize) < raw.len() {
        out.push(read_bounded_frame(&mut cursor, max_bytes).expect("valid worker frame"));
    }
    out
}

#[test]
fn post_disarm_candidate_validation_normal_return_over_budget_rejects_candidate() {
    let mut limits = ScriptLimits::default();
    limits.max_single_js_ms = 40;
    limits.max_turn_js_ms = 200;

    // QuickJS returns `Ok` normally, but post-disarm elapsed is 45ms > 40ms single-step limit.
    let reply = handle_validate_candidate_with_clock(
        "cand_1".to_string(),
        r#"export function* main() { return { ok: true }; }"#,
        &limits,
        ScriptedStepClock::from_durations([Duration::from_millis(45)]),
    );
    assert!(matches!(
        reply,
        WorkerToHostFrame::CandidateInvalid {
            ref request_id,
            kind: WorkerFailureKind::SingleStepCpuTimeout,
            code: ScriptDiagnosticCode::SingleStepCpuLimitExceeded,
        } if request_id == "cand_1"
    ));

    // When `max_turn_js_ms < max_single_js_ms`, post-disarm settlement classifies TurnCpuTimeout.
    limits.max_single_js_ms = 100;
    limits.max_turn_js_ms = 30;
    let reply_turn = handle_validate_candidate_with_clock(
        "cand_2".to_string(),
        r#"export function* main() { return { ok: true }; }"#,
        &limits,
        ScriptedStepClock::from_durations([Duration::from_millis(35)]),
    );
    assert!(matches!(
        reply_turn,
        WorkerToHostFrame::CandidateInvalid {
            kind: WorkerFailureKind::TurnCpuTimeout,
            code: ScriptDiagnosticCode::TurnCpuLimitExceeded,
            ..
        }
    ));

    // Within budget (25ms <= 30ms): candidate validates normally.
    let reply_ok = handle_validate_candidate_with_clock(
        "cand_3".to_string(),
        r#"export function* main() { return { ok: true }; }"#,
        &limits,
        ScriptedStepClock::from_durations([Duration::from_millis(25)]),
    );
    assert!(matches!(reply_ok, WorkerToHostFrame::CandidateValid { .. }));
}

#[test]
fn post_disarm_initial_step_normal_return_over_budget_emits_no_request_and_no_completion() {
    let mut limits = ScriptLimits::default();
    limits.max_single_js_ms = 40;
    limits.max_turn_js_ms = 200;

    // 1. Initial step yields normally in QuickJS, but elapsed (45ms) > 40ms:
    //    must NOT emit `Yielded`!
    {
        let mut out = Vec::new();
        let mut empty_in = Cursor::new(Vec::<u8>::new());
        let _ = handle_resident_turn_loop_with_clock(
            "exec_init_yield".to_string(),
            "nonce_a".to_string(),
            r#"export function* main(self) { return yield self.tool("Fetch", { id: 1 }); }"#,
            json!({}),
            limits.clone(),
            &mut empty_in,
            &mut out,
            ScriptedStepClock::from_durations([Duration::from_millis(45)]),
        );
        let frames = decode_all_worker_frames(&out, limits.step_frame_max_bytes());
        assert_eq!(frames.len(), 1);
        assert!(matches!(
            frames[0],
            WorkerToHostFrame::Failed {
                kind: WorkerFailureKind::SingleStepCpuTimeout,
                code: ScriptDiagnosticCode::SingleStepCpuLimitExceeded,
                cumulative_js_us: 45_000,
                ..
            }
        ));
    }

    // 2. Initial step completes directly (`return`) in QuickJS, but elapsed (45ms) > 40ms:
    //    must NOT accept final `Completed`!
    {
        let mut out = Vec::new();
        let mut empty_in = Cursor::new(Vec::<u8>::new());
        let _ = handle_resident_turn_loop_with_clock(
            "exec_init_ret".to_string(),
            "nonce_b".to_string(),
            r#"export function* main() { return { accepted: true }; }"#,
            json!({}),
            limits.clone(),
            &mut empty_in,
            &mut out,
            ScriptedStepClock::from_durations([Duration::from_millis(45)]),
        );
        let frames = decode_all_worker_frames(&out, limits.step_frame_max_bytes());
        assert_eq!(frames.len(), 1);
        assert!(matches!(
            frames[0],
            WorkerToHostFrame::Failed {
                kind: WorkerFailureKind::SingleStepCpuTimeout,
                code: ScriptDiagnosticCode::SingleStepCpuLimitExceeded,
                cumulative_js_us: 45_000,
                ..
            }
        ));
    }
}

#[test]
fn post_disarm_final_resume_step_over_cumulative_or_single_budget_rejects_final_return() {
    let mut limits = ScriptLimits::default();
    limits.max_single_js_ms = 50;
    limits.max_turn_js_ms = 60;

    let exec_id = "exec_last_step".to_string();
    let nonce = "nonce_final".to_string();
    let req0 = expected_step_request_id(&exec_id, &nonce, 0);
    let resume_wire = encode_bounded_frame(
        &HostToWorkerFrame::ResumeValue {
            execution_id: exec_id.clone(),
            step_seq: 0,
            request_id: req0,
            value: json!({ "v": 42 }),
        },
        limits.step_frame_max_bytes(),
    )
    .unwrap();

    // Case A: Step 0 uses 35ms (<= 50ms single, <= 60ms turn) -> emits `Yielded`.
    //         Step 1 (the final `return`) returns `Ok` normally in 30ms (<= 50ms single!),
    //         pushing cumulative_js = 65ms > 60ms turn limit -> must emit `Failed { TurnCpuTimeout }`,
    //         NEVER `Completed`!
    {
        let mut reader = Cursor::new(resume_wire.clone());
        let mut out = Vec::new();
        let _ = handle_resident_turn_loop_with_clock(
            exec_id.clone(),
            nonce.clone(),
            r#"
            export function* main(self) {
              const x = yield self.tool("Fetch", {});
              return { final_answer: x.v };
            }
            "#,
            json!({}),
            limits.clone(),
            &mut reader,
            &mut out,
            ScriptedStepClock::from_durations([
                Duration::from_millis(35),
                Duration::from_millis(30),
            ]),
        );
        let frames = decode_all_worker_frames(&out, limits.step_frame_max_bytes());
        assert_eq!(frames.len(), 2);
        assert!(matches!(
            frames[0],
            WorkerToHostFrame::Yielded { step_seq: 0, .. }
        ));
        assert!(matches!(
            frames[1],
            WorkerToHostFrame::Failed {
                kind: WorkerFailureKind::TurnCpuTimeout,
                code: ScriptDiagnosticCode::TurnCpuLimitExceeded,
                cumulative_js_us: 65_000,
                ..
            }
        ));
    }

    // Case B: Step 0 uses 20ms; Step 1 (final `return`) returns `Ok` normally in 55ms (> 50ms single)
    //         while cumulative_js = 75ms <= 200ms turn limit -> `SingleStepCpuTimeout`.
    {
        let mut wide_turn = limits.clone();
        wide_turn.max_turn_js_ms = 200;
        let mut reader = Cursor::new(resume_wire.clone());
        let mut out = Vec::new();
        let _ = handle_resident_turn_loop_with_clock(
            exec_id.clone(),
            nonce.clone(),
            r#"
            export function* main(self) {
              const x = yield self.tool("Fetch", {});
              return { final_answer: x.v };
            }
            "#,
            json!({}),
            wide_turn.clone(),
            &mut reader,
            &mut out,
            ScriptedStepClock::from_durations([
                Duration::from_millis(20),
                Duration::from_millis(55),
            ]),
        );
        let frames = decode_all_worker_frames(&out, wide_turn.step_frame_max_bytes());
        assert_eq!(frames.len(), 2);
        assert!(matches!(
            frames[1],
            WorkerToHostFrame::Failed {
                kind: WorkerFailureKind::SingleStepCpuTimeout,
                code: ScriptDiagnosticCode::SingleStepCpuLimitExceeded,
                cumulative_js_us: 75_000,
                ..
            }
        ));
    }

    // Case C: Interrupt flag set right as final `return` finishes normally within 10ms -> still rejected!
    {
        let mut reader = Cursor::new(resume_wire);
        let mut out = Vec::new();
        let _ = handle_resident_turn_loop_with_clock(
            exec_id,
            nonce,
            r#"
            export function* main(self) {
              const x = yield self.tool("Fetch", {});
              return { final_answer: x.v };
            }
            "#,
            json!({}),
            limits.clone(),
            &mut reader,
            &mut out,
            ScriptedStepClock::from_steps([
                (Duration::from_millis(10), false, false),
                (Duration::from_millis(10), true, false),
            ]),
        );
        let frames = decode_all_worker_frames(&out, limits.step_frame_max_bytes());
        assert_eq!(frames.len(), 2);
        assert!(matches!(
            frames[1],
            WorkerToHostFrame::Failed {
                kind: WorkerFailureKind::SingleStepCpuTimeout,
                code: ScriptDiagnosticCode::SingleStepCpuLimitExceeded,
                ..
            }
        ));
    }
}
