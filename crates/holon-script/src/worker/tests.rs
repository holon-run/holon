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

#[test]
fn zero_remaining_budget_never_enters_js_and_raw_submillisecond_durations_accumulate_exact_ns() {
    // 1. Zero `max_single_js_ms` or zero `max_turn_js_ms` must reject BEFORE entering QuickJS
    //    (even if the source has a syntax error or runtime throw that would otherwise classify differently!).
    let syntax_bomb = "export function* main( { SYNTAX_BOMB_SHOULD_NOT_EVEN_PARSE";

    let mut zero_single = ScriptLimits::default();
    zero_single.max_single_js_ms = 0;
    let cand_zero_single = handle_validate_candidate_with_clock(
        "c_z1".to_string(),
        syntax_bomb,
        &zero_single,
        ScriptedStepClock::from_durations([]),
    );
    assert!(matches!(
        cand_zero_single,
        WorkerToHostFrame::CandidateInvalid {
            kind: WorkerFailureKind::SingleStepCpuTimeout,
            code: ScriptDiagnosticCode::SingleStepCpuLimitExceeded,
            ..
        }
    ));

    let mut zero_turn = ScriptLimits::default();
    zero_turn.max_turn_js_ms = 0;
    let cand_zero_turn = handle_validate_candidate_with_clock(
        "c_z2".to_string(),
        syntax_bomb,
        &zero_turn,
        ScriptedStepClock::from_durations([]),
    );
    assert!(matches!(
        cand_zero_turn,
        WorkerToHostFrame::CandidateInvalid {
            kind: WorkerFailureKind::TurnCpuTimeout,
            code: ScriptDiagnosticCode::TurnCpuLimitExceeded,
            ..
        }
    ));

    {
        let mut out = Vec::new();
        let mut empty_in = Cursor::new(Vec::<u8>::new());
        let _ = handle_resident_turn_loop_with_clock(
            "exec_z0".to_string(),
            "nonce_z0".to_string(),
            syntax_bomb,
            json!({}),
            zero_single,
            &mut empty_in,
            &mut out,
            ScriptedStepClock::from_durations([]),
        );
        let frames = decode_all_worker_frames(&out, ScriptLimits::default().step_frame_max_bytes());
        assert_eq!(frames.len(), 1);
        assert!(matches!(
            frames[0],
            WorkerToHostFrame::Failed {
                kind: WorkerFailureKind::SingleStepCpuTimeout,
                code: ScriptDiagnosticCode::SingleStepCpuLimitExceeded,
                cumulative_js_us: 0,
                ..
            }
        ));
    }

    // 2. Step 0 consumes the exact 50ms turn budget (leaving 0ns balance) -> Step 1 must NOT enter JS
    //    (even though Step 1 would throw an uncaught exception if executed!).
    {
        let mut exact_limits = ScriptLimits::default();
        exact_limits.max_single_js_ms = 50;
        exact_limits.max_turn_js_ms = 50;
        let exec_id = "exec_exact_zero_rem".to_string();
        let nonce = "nonce_rem".to_string();
        let resume_wire = encode_bounded_frame(
            &HostToWorkerFrame::ResumeValue {
                execution_id: exec_id.clone(),
                step_seq: 0,
                request_id: expected_step_request_id(&exec_id, &nonce, 0),
                value: json!(1),
            },
            exact_limits.step_frame_max_bytes(),
        )
        .unwrap();
        let mut reader = Cursor::new(resume_wire);
        let mut out = Vec::new();
        let _ = handle_resident_turn_loop_with_clock(
            exec_id,
            nonce,
            r#"
            export function* main(self) {
              yield self.tool("Fetch", {});
              throw new Error("MUST_NOT_ENTER_JS_WITH_ZERO_REMAINING_BUDGET");
            }
            "#,
            json!({}),
            exact_limits.clone(),
            &mut reader,
            &mut out,
            ScriptedStepClock::from_durations([Duration::from_millis(50)]),
        );
        let frames = decode_all_worker_frames(&out, exact_limits.step_frame_max_bytes());
        assert_eq!(frames.len(), 2);
        assert!(matches!(frames[0], WorkerToHostFrame::Yielded { .. }));
        assert!(matches!(
            frames[1],
            WorkerToHostFrame::Failed {
                kind: WorkerFailureKind::TurnCpuTimeout,
                code: ScriptDiagnosticCode::TurnCpuLimitExceeded,
                cumulative_js_us: 50_000,
                ..
            }
        ));
    }

    // 3. Raw `Duration` sub-millisecond accumulation: `max_turn_js_ms = 1` (1,000us),
    //    Step 0 = 600us + Step 1 final `return` = 500us -> 1,100us > 1,000us -> `TurnCpuTimeout`!
    //    (Millisecond-truncated accounting `0ms + 0ms = 0ms` would have missed this.)
    {
        let mut subms_limits = ScriptLimits::default();
        subms_limits.max_single_js_ms = 1;
        subms_limits.max_turn_js_ms = 1;
        let exec_id = "exec_subms".to_string();
        let nonce = "nonce_subms".to_string();
        let resume_wire = encode_bounded_frame(
            &HostToWorkerFrame::ResumeValue {
                execution_id: exec_id.clone(),
                step_seq: 0,
                request_id: expected_step_request_id(&exec_id, &nonce, 0),
                value: json!(9),
            },
            subms_limits.step_frame_max_bytes(),
        )
        .unwrap();
        let mut reader = Cursor::new(resume_wire);
        let mut out = Vec::new();
        let _ = handle_resident_turn_loop_with_clock(
            exec_id,
            nonce,
            r#"
            export function* main(self) {
              const v = yield self.tool("Fetch", {});
              return { v };
            }
            "#,
            json!({}),
            subms_limits.clone(),
            &mut reader,
            &mut out,
            ScriptedStepClock::from_durations([
                Duration::from_micros(600),
                Duration::from_micros(500),
            ]),
        );
        let frames = decode_all_worker_frames(&out, subms_limits.step_frame_max_bytes());
        assert_eq!(frames.len(), 2);
        assert!(matches!(
            frames[1],
            WorkerToHostFrame::Failed {
                kind: WorkerFailureKind::TurnCpuTimeout,
                code: ScriptDiagnosticCode::TurnCpuLimitExceeded,
                cumulative_js_us: 1_100,
                ..
            }
        ));
    }
}
