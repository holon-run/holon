use crate::limits::{ScriptLimits, HARD_MAX_BOOTSTRAP_FRAME_BYTES};
use crate::protocol::{
    expected_step_request_id, read_bounded_frame, validate_value_bounds, write_bounded_frame,
    HostToWorkerFrame, ProtocolError, ScriptDiagnosticCode, ScriptRequest, WorkerFailureKind,
    WorkerToHostFrame,
};
use rquickjs::promise::PromiseState;
use rquickjs::{
    CatchResultExt, CaughtError, Context, Ctx, Function, Module, Object, Persistent, Runtime,
    Value as JsValue,
};
use serde::Deserialize;
use serde_json::Value;
use std::ffi::OsString;
use std::io::{self, BufReader, BufWriter};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Internal CLI subcommand invoked by the parent host on the same `holon` binary.
pub const INTERNAL_WORKER_SUBCOMMAND: &str = "__holon-script-worker";

/// Checks process arguments at the top of `holon`'s `main()` before initializing
/// daemon logs, tracing, clap, or Tokio. Returns `Some(ExitCode)` if handled as a worker.
pub fn maybe_run_internal_worker_from_env() -> Option<ExitCode> {
    maybe_run_from_args_os(std::env::args_os())
}

pub fn maybe_run_from_args_os<I>(mut args: I) -> Option<ExitCode>
where
    I: Iterator<Item = OsString>,
{
    let _bin = args.next()?;
    let first = args.next()?;
    if first == INTERNAL_WORKER_SUBCOMMAND {
        Some(run_stdio_worker())
    } else {
        None
    }
}

const CONTROLLER_JS: &str = r#"
(function() {
  "use strict";

  if (typeof std !== "undefined" ||
      typeof os !== "undefined" ||
      typeof require !== "undefined" ||
      typeof fetch !== "undefined" ||
      typeof process !== "undefined" ||
      typeof XMLHttpRequest !== "undefined" ||
      typeof WebSocket !== "undefined") {
    throw new Error("Impure QuickJS environment detected");
  }

  const REQUEST_TAG = Symbol("holon_script.request");
  const GEN_FN_CONSTRUCTOR = (function* () {}).constructor;

  const deepFreeze = (val) => {
    if (val !== null && typeof val === "object" && !Object.isFrozen(val)) {
      Object.freeze(val);
      for (const k of Object.keys(val)) {
        deepFreeze(val[k]);
      }
    }
    return val;
  };

  const normalizeJsonSafe = (val, allowUndefinedAsNull) => {
    if (val === undefined) {
      if (allowUndefinedAsNull) {
        return { ok: true, value: null };
      }
      return { ok: false };
    }
    if (typeof val === "function" || typeof val === "symbol" || typeof val === "bigint") {
      return { ok: false };
    }
    let encoded;
    try {
      encoded = JSON.stringify(val, (_k, v) => {
        if (typeof v === "number" && !Number.isFinite(v)) {
          throw new TypeError("non_finite_number");
        }
        if (typeof v === "bigint" || typeof v === "function" || typeof v === "symbol") {
          throw new TypeError("non_json_type");
        }
        return v;
      });
    } catch (_err) {
      return { ok: false };
    }
    if (encoded === undefined) {
      if (allowUndefinedAsNull) {
        return { ok: true, value: null };
      }
      return { ok: false };
    }
    return { ok: true, value: JSON.parse(encoded) };
  };

  // Inert request constructors: calling self.think / self.tool without `yield`
  // constructs a frozen descriptor and produces ZERO host dispatches.
  const selfApi = Object.freeze({
    think(...args) {
      const hasArg = args.length >= 1;
      const rawInput = hasArg ? args[0] : undefined;
      const desc = {
        kind: "think",
        hasArg,
        rawInput
      };
      Object.defineProperty(desc, REQUEST_TAG, {
        value: true,
        enumerable: false,
        writable: false,
        configurable: false
      });
      return Object.freeze(desc);
    },
    tool(...args) {
      const hasName = args.length >= 1;
      const rawName = hasName ? args[0] : undefined;
      const rawArgs = args.length >= 2 && args[1] !== undefined ? args[1] : {};
      const desc = {
        kind: "tool",
        hasName,
        rawName,
        rawArgs
      };
      Object.defineProperty(desc, REQUEST_TAG, {
        value: true,
        enumerable: false,
        writable: false,
        configurable: false
      });
      return Object.freeze(desc);
    }
  });

  const validateEntry = (mainVal) => {
    if (typeof mainVal !== "function") {
      return { ok: false, code: "missing_or_non_function_main" };
    }
    const tag = Object.prototype.toString.call(mainVal);
    if (mainVal.constructor !== GEN_FN_CONSTRUCTOR || tag !== "[object GeneratorFunction]") {
      return { ok: false, code: "non_generator_main" };
    }
    return { ok: true, code: null };
  };

  const formatStepResult = (step) => {
    if (!step || typeof step !== "object") {
      return JSON.stringify({ state: "invalid_request" });
    }

    if (step.done) {
      const res = normalizeJsonSafe(step.value, true);
      if (!res.ok) {
        return JSON.stringify({ state: "invalid_return" });
      }
      return JSON.stringify({
        state: "completed",
        value: res.value
      });
    }

    const yielded = step.value;
    if (!yielded || typeof yielded !== "object" || yielded[REQUEST_TAG] !== true) {
      return JSON.stringify({ state: "invalid_request" });
    }

    if (yielded.kind === "think") {
      if (!yielded.hasArg || yielded.rawInput === undefined) {
        return JSON.stringify({ state: "invalid_request" });
      }
      const res = normalizeJsonSafe(yielded.rawInput, false);
      if (!res.ok) {
        return JSON.stringify({ state: "invalid_request" });
      }
      return JSON.stringify({
        state: "yielded",
        request: {
          kind: "think",
          input: res.value
        }
      });
    }

    if (yielded.kind === "tool") {
      if (!yielded.hasName || typeof yielded.rawName !== "string" || yielded.rawName.trim().length === 0) {
        return JSON.stringify({ state: "invalid_request" });
      }
      if (yielded.rawArgs === null || typeof yielded.rawArgs !== "object" || Array.isArray(yielded.rawArgs)) {
        return JSON.stringify({ state: "invalid_request" });
      }
      const res = normalizeJsonSafe(yielded.rawArgs, false);
      if (!res.ok) {
        return JSON.stringify({ state: "invalid_request" });
      }
      return JSON.stringify({
        state: "yielded",
        request: {
          kind: "tool",
          name: yielded.rawName,
          args: res.value
        }
      });
    }

    return JSON.stringify({ state: "invalid_request" });
  };

  return {
    checkExport(mainVal) {
      return JSON.stringify(validateEntry(mainVal));
    },
    createSession(mainVal, inputJson) {
      const check = validateEntry(mainVal);
      if (!check.ok) {
        throw new TypeError("invalid_entrypoint");
      }
      const frozenInput = deepFreeze(JSON.parse(inputJson));
      const gen = mainVal(selfApi, frozenInput);
      const genTag = Object.prototype.toString.call(gen);
      if (!gen || typeof gen.next !== "function" || typeof gen.throw !== "function" || genTag !== "[object Generator]") {
        throw new TypeError("invalid_generator_instance");
      }

      return function stepGenerator(mode, payloadJson) {
        if (mode === "start") {
          return formatStepResult(gen.next());
        }
        if (mode === "next") {
          const val = deepFreeze(JSON.parse(payloadJson));
          return formatStepResult(gen.next(val));
        }
        if (mode === "throw") {
          const errSpec = JSON.parse(payloadJson);
          const err = new Error(errSpec.message || "recoverable driver error");
          err.name = errSpec.kind === "tool_business_error" ? "ToolBusinessError" : "RecoverableModelError";
          err.kind = errSpec.kind;
          err.code = errSpec.code || "DRIVER_ERROR";
          err.retryable = Boolean(errSpec.retryable);
          Object.freeze(err);
          return formatStepResult(gen.throw(err));
        }
        throw new Error("unknown_step_mode");
      };
    }
  };
})()
"#;

#[derive(Debug, Deserialize)]
struct EntryCheckOut {
    ok: bool,
    #[serde(default)]
    code: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
enum RawStepOut {
    Yielded { request: ScriptRequest },
    Completed { value: Value },
    InvalidRequest,
    InvalidReturn,
}

pub(crate) trait WorkerClock: Send + Sync + 'static {
    fn now_ns(&self) -> u64;

    fn on_disarm_now_ns(&self) -> u64 {
        self.now_ns()
    }

    #[cfg(test)]
    fn simulate_post_step_interrupt_flags(&self) -> (bool, bool) {
        (false, false)
    }
}

pub(crate) struct SystemMonotonicClock {
    epoch: Instant,
}

impl SystemMonotonicClock {
    pub(crate) fn new() -> Self {
        Self {
            epoch: Instant::now(),
        }
    }
}

impl WorkerClock for SystemMonotonicClock {
    fn now_ns(&self) -> u64 {
        self.epoch.elapsed().as_nanos().min(u64::MAX as u128 - 1) as u64
    }
}

struct JsTimerGate {
    clock: Arc<dyn WorkerClock>,
    /// `u64::MAX` means QuickJS is idle (no deadline armed).
    deadline_ns: AtomicU64,
    single_step_timed_out: AtomicBool,
    turn_total_timed_out: AtomicBool,
    step_capped_by_turn: AtomicBool,
}

impl JsTimerGate {
    fn with_clock(clock: Arc<dyn WorkerClock>) -> Self {
        Self {
            clock,
            deadline_ns: AtomicU64::new(u64::MAX),
            single_step_timed_out: AtomicBool::new(false),
            turn_total_timed_out: AtomicBool::new(false),
            step_capped_by_turn: AtomicBool::new(false),
        }
    }

    fn now_ns(&self) -> u64 {
        self.clock.now_ns()
    }

    fn arm(&self, single_budget: Duration, remaining_turn_budget: Duration) -> u64 {
        self.single_step_timed_out.store(false, Ordering::SeqCst);
        self.turn_total_timed_out.store(false, Ordering::SeqCst);
        let capped_by_turn = remaining_turn_budget < single_budget;
        self.step_capped_by_turn
            .store(capped_by_turn, Ordering::SeqCst);
        let effective = single_budget.min(remaining_turn_budget);
        let start_ns = self.now_ns();
        let deadline_ns =
            start_ns.saturating_add(effective.as_nanos().min(u64::MAX as u128 / 2) as u64);
        self.deadline_ns.store(deadline_ns, Ordering::SeqCst);
        start_ns
    }

    fn disarm(&self, step_start_ns: u64) -> Duration {
        self.deadline_ns.store(u64::MAX, Ordering::SeqCst);
        #[cfg(test)]
        {
            let (single_flag, turn_flag) = self.clock.simulate_post_step_interrupt_flags();
            if single_flag {
                self.single_step_timed_out.store(true, Ordering::SeqCst);
            }
            if turn_flag {
                self.turn_total_timed_out.store(true, Ordering::SeqCst);
            }
        }
        let end_ns = self.clock.on_disarm_now_ns();
        Duration::from_nanos(end_ns.saturating_sub(step_start_ns))
    }

    fn poll_interrupt(&self) -> bool {
        let dl = self.deadline_ns.load(Ordering::Relaxed);
        if dl == u64::MAX {
            return false;
        }
        if self.now_ns() >= dl {
            if self.step_capped_by_turn.load(Ordering::Relaxed) {
                self.turn_total_timed_out.store(true, Ordering::SeqCst);
            } else {
                self.single_step_timed_out.store(true, Ordering::SeqCst);
            }
            return true;
        }
        false
    }
}

/// Settles post-`disarm` single-step and cumulative JS CPU budgets plus interrupt flags.
///
/// Must run IMMEDIATELY after `timer.disarm(...)` even when QuickJS returned `Ok(...)`
/// (e.g., finishing in native/module code or crossing a budget boundary on the final `return`),
/// so an over-budget step never publishes a candidate version, emits a `Yielded` request,
/// or accepts a final `Completed` return. Host `watchdog_grace_ms` is solely for kill/reap.
fn settle_post_disarm_js_budget(
    step_elapsed: Duration,
    cumulative_js: Duration,
    timer: &JsTimerGate,
    limits: &ScriptLimits,
) -> Option<(WorkerFailureKind, ScriptDiagnosticCode)> {
    if timer.turn_total_timed_out.load(Ordering::SeqCst) {
        return Some((
            WorkerFailureKind::TurnCpuTimeout,
            ScriptDiagnosticCode::TurnCpuLimitExceeded,
        ));
    }
    if timer.single_step_timed_out.load(Ordering::SeqCst) {
        return Some((
            WorkerFailureKind::SingleStepCpuTimeout,
            ScriptDiagnosticCode::SingleStepCpuLimitExceeded,
        ));
    }
    if timer.step_capped_by_turn.load(Ordering::SeqCst) && cumulative_js > limits.turn_js_timeout()
    {
        return Some((
            WorkerFailureKind::TurnCpuTimeout,
            ScriptDiagnosticCode::TurnCpuLimitExceeded,
        ));
    }
    if step_elapsed > limits.single_js_timeout() {
        return Some((
            WorkerFailureKind::SingleStepCpuTimeout,
            ScriptDiagnosticCode::SingleStepCpuLimitExceeded,
        ));
    }
    if cumulative_js > limits.turn_js_timeout() {
        return Some((
            WorkerFailureKind::TurnCpuTimeout,
            ScriptDiagnosticCode::TurnCpuLimitExceeded,
        ));
    }
    None
}

/// Internal classification signals extracted from QuickJS WITHOUT propagating raw exception text.
struct CaughtHints {
    default_kind: WorkerFailureKind,
    default_code: ScriptDiagnosticCode,
    looks_like_oom: bool,
    looks_like_stack_overflow: bool,
}

fn extract_caught_hints(
    default_kind: WorkerFailureKind,
    default_code: ScriptDiagnosticCode,
    caught: CaughtError<'_>,
) -> CaughtHints {
    let is_null_val = matches!(&caught, CaughtError::Value(v) if v.is_null());
    let mut looks_like_oom = is_null_val;
    let mut looks_like_stack_overflow = false;

    // Inspect engine indicators solely as boolean flags; immediately drop raw JS text/stacks.
    let probe = match &caught {
        CaughtError::Exception(ex) => ex.message().unwrap_or_default(),
        CaughtError::Value(_) => String::new(),
        CaughtError::Error(err) => err.to_string(),
    };
    let lower = probe.to_ascii_lowercase();
    if lower.contains("out of memory") || lower.contains("allocation") {
        looks_like_oom = true;
    }
    if lower.contains("stack overflow") || lower.contains("maximum call stack size exceeded") {
        looks_like_stack_overflow = true;
    }

    CaughtHints {
        default_kind,
        default_code,
        looks_like_oom,
        looks_like_stack_overflow,
    }
}

/// Must only be called OUTSIDE `Context::with(...)` so `Runtime`'s internal `RefCell` is free.
/// Returns strictly controlled enums (zero untrusted strings).
fn classify_caught_failure(
    hints: CaughtHints,
    timer: &JsTimerGate,
    rt: &Runtime,
    limits: &ScriptLimits,
) -> (WorkerFailureKind, ScriptDiagnosticCode) {
    if timer.turn_total_timed_out.load(Ordering::SeqCst) {
        return (
            WorkerFailureKind::TurnCpuTimeout,
            ScriptDiagnosticCode::TurnCpuLimitExceeded,
        );
    }
    if timer.single_step_timed_out.load(Ordering::SeqCst) {
        return (
            WorkerFailureKind::SingleStepCpuTimeout,
            ScriptDiagnosticCode::SingleStepCpuLimitExceeded,
        );
    }

    let mem_used = rt.memory_usage().memory_used_size.max(0) as usize;
    let near_heap_cap = limits.js_heap_limit_bytes > 0
        && mem_used.saturating_add(131_072) >= limits.js_heap_limit_bytes;
    if hints.looks_like_oom && (near_heap_cap || mem_used > 0) {
        return (
            WorkerFailureKind::MemoryLimitExceeded,
            ScriptDiagnosticCode::HeapMemoryLimitExceeded,
        );
    }

    if hints.looks_like_stack_overflow {
        return (
            WorkerFailureKind::StackLimitExceeded,
            ScriptDiagnosticCode::CallStackLimitExceeded,
        );
    }

    (hints.default_kind, hints.default_code)
}

/// Entrypoint for the isolated QuickJS child process (`holon __holon-script-worker`).
pub fn run_stdio_worker() -> ExitCode {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut reader = BufReader::new(stdin.lock());
    let mut writer = BufWriter::new(stdout.lock());

    let default_limits = ScriptLimits::default();
    let first_frame: HostToWorkerFrame =
        match read_bounded_frame(&mut reader, HARD_MAX_BOOTSTRAP_FRAME_BYTES) {
            Ok(f) => f,
            Err(ProtocolError::UnexpectedEof) => return ExitCode::SUCCESS,
            Err(_) => {
                let _ = write_bounded_frame(
                    &mut writer,
                    &WorkerToHostFrame::Failed {
                        execution_id: None,
                        worker_pid: std::process::id(),
                        kind: WorkerFailureKind::ProtocolViolation,
                        code: ScriptDiagnosticCode::MalformedWireFrame,
                        cumulative_js_us: 0,
                    },
                    default_limits.step_frame_max_bytes(),
                );
                return ExitCode::from(2);
            }
        };

    match first_frame {
        HostToWorkerFrame::Shutdown => ExitCode::SUCCESS,
        HostToWorkerFrame::ValidateCandidate {
            request_id,
            source,
            limits,
        } => {
            let reply = handle_validate_candidate(request_id, &source, &limits);
            let _ = write_bounded_frame(&mut writer, &reply, limits.step_frame_max_bytes());
            ExitCode::SUCCESS
        }
        HostToWorkerFrame::StartTurn {
            execution_id,
            request_nonce,
            source,
            input,
            limits,
        } => handle_resident_turn_loop(
            execution_id,
            request_nonce,
            &source,
            input,
            limits,
            &mut reader,
            &mut writer,
        ),
        other => {
            let exec_id = match other {
                HostToWorkerFrame::ResumeValue { execution_id, .. }
                | HostToWorkerFrame::ResumeThrow { execution_id, .. } => Some(execution_id),
                _ => None,
            };
            let _ = write_bounded_frame(
                &mut writer,
                &WorkerToHostFrame::Failed {
                    execution_id: exec_id,
                    worker_pid: std::process::id(),
                    kind: WorkerFailureKind::ProtocolViolation,
                    code: ScriptDiagnosticCode::UnexpectedInitialFrame,
                    cumulative_js_us: 0,
                },
                default_limits.step_frame_max_bytes(),
            );
            ExitCode::from(3)
        }
    }
}

fn init_bounded_runtime_with_clock(
    limits: &ScriptLimits,
    clock: Arc<dyn WorkerClock>,
) -> Result<(Runtime, Context, Arc<JsTimerGate>, u64), ScriptDiagnosticCode> {
    let init_start = Instant::now();
    let rt = Runtime::new().map_err(|_| ScriptDiagnosticCode::HeapMemoryLimitExceeded)?;
    rt.set_memory_limit(limits.js_heap_limit_bytes);
    rt.set_max_stack_size(limits.js_stack_limit_bytes);

    let timer = Arc::new(JsTimerGate::with_clock(clock));
    let timer_hook = Arc::clone(&timer);
    rt.set_interrupt_handler(Some(Box::new(move || timer_hook.poll_interrupt())));

    let ctx = Context::full(&rt).map_err(|_| ScriptDiagnosticCode::HeapMemoryLimitExceeded)?;
    let init_us = init_start.elapsed().as_micros() as u64;
    Ok((rt, ctx, timer, init_us))
}

fn load_module_and_main<'js>(ctx: &Ctx<'js>, source: &str) -> Result<JsValue<'js>, CaughtHints> {
    let clean_src = source.strip_prefix('\u{feff}').unwrap_or(source);
    let declared = Module::declare(ctx.clone(), "program.mjs", clean_src)
        .catch(ctx)
        .map_err(|e| {
            extract_caught_hints(
                WorkerFailureKind::ModuleLoadError,
                ScriptDiagnosticCode::ModuleSyntaxOrLoadError,
                e,
            )
        })?;
    let (evaluated, promise) = declared.eval().catch(ctx).map_err(|e| {
        extract_caught_hints(
            WorkerFailureKind::ModuleLoadError,
            ScriptDiagnosticCode::ModuleSyntaxOrLoadError,
            e,
        )
    })?;

    match promise.state() {
        PromiseState::Resolved => {}
        PromiseState::Pending => {
            return Err(CaughtHints {
                default_kind: WorkerFailureKind::BackgroundJobForbidden,
                default_code: ScriptDiagnosticCode::TopLevelAwaitForbidden,
                looks_like_oom: false,
                looks_like_stack_overflow: false,
            });
        }
        PromiseState::Rejected => {
            let err = promise
                .finish::<()>()
                .catch(ctx)
                .err()
                .map(|e| {
                    extract_caught_hints(
                        WorkerFailureKind::ModuleLoadError,
                        ScriptDiagnosticCode::ModuleSyntaxOrLoadError,
                        e,
                    )
                })
                .unwrap_or(CaughtHints {
                    default_kind: WorkerFailureKind::ModuleLoadError,
                    default_code: ScriptDiagnosticCode::ModuleSyntaxOrLoadError,
                    looks_like_oom: false,
                    looks_like_stack_overflow: false,
                });
            return Err(err);
        }
    }

    evaluated.get("main").catch(ctx).map_err(|e| {
        extract_caught_hints(
            WorkerFailureKind::InvalidEntrypoint,
            ScriptDiagnosticCode::MissingOrNonFunctionMain,
            e,
        )
    })
}

fn handle_validate_candidate(
    request_id: String,
    source: &str,
    limits: &ScriptLimits,
) -> WorkerToHostFrame {
    handle_validate_candidate_with_clock(
        request_id,
        source,
        limits,
        Arc::new(SystemMonotonicClock::new()),
    )
}

pub(crate) fn handle_validate_candidate_with_clock(
    request_id: String,
    source: &str,
    limits: &ScriptLimits,
    clock: Arc<dyn WorkerClock>,
) -> WorkerToHostFrame {
    let worker_pid = std::process::id();
    if source.len() > limits.max_program_bytes {
        return WorkerToHostFrame::CandidateInvalid {
            request_id,
            kind: WorkerFailureKind::PayloadLimitExceeded,
            code: ScriptDiagnosticCode::ProgramSizeExceeded,
        };
    }

    // Zero budget must NEVER enter QuickJS.
    if limits.turn_js_timeout().is_zero() {
        return WorkerToHostFrame::CandidateInvalid {
            request_id,
            kind: WorkerFailureKind::TurnCpuTimeout,
            code: ScriptDiagnosticCode::TurnCpuLimitExceeded,
        };
    }
    if limits.single_js_timeout().is_zero() {
        return WorkerToHostFrame::CandidateInvalid {
            request_id,
            kind: WorkerFailureKind::SingleStepCpuTimeout,
            code: ScriptDiagnosticCode::SingleStepCpuLimitExceeded,
        };
    }

    let (rt, ctx, timer, quickjs_init_us) = match init_bounded_runtime_with_clock(limits, clock) {
        Ok(t) => t,
        Err(code) => {
            return WorkerToHostFrame::CandidateInvalid {
                request_id,
                kind: WorkerFailureKind::MemoryLimitExceeded,
                code,
            };
        }
    };

    let arm_at = timer.arm(limits.single_js_timeout(), limits.turn_js_timeout());
    let eval_res: Result<String, CaughtHints> = ctx.with(|ctx| {
        let controller: Object = ctx
            .eval(CONTROLLER_JS.as_bytes())
            .catch(&ctx)
            .map_err(|e| {
                extract_caught_hints(
                    WorkerFailureKind::ModuleLoadError,
                    ScriptDiagnosticCode::ControllerInitFailed,
                    e,
                )
            })?;
        let check_fn: Function = controller.get("checkExport").catch(&ctx).map_err(|e| {
            extract_caught_hints(
                WorkerFailureKind::ModuleLoadError,
                ScriptDiagnosticCode::ControllerInitFailed,
                e,
            )
        })?;

        let main_val = load_module_and_main(&ctx, source)?;
        check_fn.call((main_val,)).catch(&ctx).map_err(|e| {
            extract_caught_hints(
                WorkerFailureKind::InvalidEntrypoint,
                ScriptDiagnosticCode::NonGeneratorMain,
                e,
            )
        })
    });
    let validate_elapsed = timer.disarm(arm_at);
    if let Some((kind, code)) =
        settle_post_disarm_js_budget(validate_elapsed, validate_elapsed, &timer, limits)
    {
        return WorkerToHostFrame::CandidateInvalid {
            request_id,
            kind,
            code,
        };
    }

    let raw_check = match eval_res {
        Ok(s) => s,
        Err(hints) => {
            let (kind, code) = classify_caught_failure(hints, &timer, &rt, limits);
            return WorkerToHostFrame::CandidateInvalid {
                request_id,
                kind,
                code,
            };
        }
    };

    if rt.is_job_pending() {
        return WorkerToHostFrame::CandidateInvalid {
            request_id,
            kind: WorkerFailureKind::BackgroundJobForbidden,
            code: ScriptDiagnosticCode::BackgroundMicrotaskForbidden,
        };
    }

    match serde_json::from_str::<EntryCheckOut>(&raw_check) {
        Ok(parsed) if parsed.ok => WorkerToHostFrame::CandidateValid {
            request_id,
            worker_pid,
            quickjs_init_us,
            validate_js_us: validate_elapsed.as_micros() as u64,
            quickjs_heap_bytes: rt.memory_usage().memory_used_size.max(0) as u64,
        },
        Ok(parsed) => {
            let code = if parsed.code.as_deref() == Some("missing_or_non_function_main") {
                ScriptDiagnosticCode::MissingOrNonFunctionMain
            } else {
                ScriptDiagnosticCode::NonGeneratorMain
            };
            WorkerToHostFrame::CandidateInvalid {
                request_id,
                kind: WorkerFailureKind::InvalidEntrypoint,
                code,
            }
        }
        Err(_) => WorkerToHostFrame::CandidateInvalid {
            request_id,
            kind: WorkerFailureKind::InvalidEntrypoint,
            code: ScriptDiagnosticCode::NonGeneratorMain,
        },
    }
}

fn handle_resident_turn_loop<R: io::Read, W: io::Write>(
    execution_id: String,
    request_nonce: String,
    source: &str,
    input: Value,
    limits: ScriptLimits,
    reader: &mut R,
    writer: &mut W,
) -> ExitCode {
    handle_resident_turn_loop_with_clock(
        execution_id,
        request_nonce,
        source,
        input,
        limits,
        reader,
        writer,
        Arc::new(SystemMonotonicClock::new()),
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn handle_resident_turn_loop_with_clock<R: io::Read, W: io::Write>(
    execution_id: String,
    request_nonce: String,
    source: &str,
    input: Value,
    limits: ScriptLimits,
    reader: &mut R,
    writer: &mut W,
    clock: Arc<dyn WorkerClock>,
) -> ExitCode {
    let worker_pid = std::process::id();
    let step_frame_max = limits.step_frame_max_bytes();

    if source.len() > limits.max_program_bytes {
        let _ = write_bounded_frame(
            writer,
            &WorkerToHostFrame::Failed {
                execution_id: Some(execution_id),
                worker_pid,
                kind: WorkerFailureKind::PayloadLimitExceeded,
                code: ScriptDiagnosticCode::ProgramSizeExceeded,
                cumulative_js_us: 0,
            },
            step_frame_max,
        );
        return ExitCode::SUCCESS;
    }

    if validate_value_bounds(&input, &limits).is_err() {
        let _ = write_bounded_frame(
            writer,
            &WorkerToHostFrame::Failed {
                execution_id: Some(execution_id),
                worker_pid,
                kind: WorkerFailureKind::PayloadLimitExceeded,
                code: ScriptDiagnosticCode::PayloadBoundsExceeded,
                cumulative_js_us: 0,
            },
            step_frame_max,
        );
        return ExitCode::SUCCESS;
    }

    // Zero budget must NEVER enter QuickJS.
    if limits.turn_js_timeout().is_zero() {
        let _ = write_bounded_frame(
            writer,
            &WorkerToHostFrame::Failed {
                execution_id: Some(execution_id),
                worker_pid,
                kind: WorkerFailureKind::TurnCpuTimeout,
                code: ScriptDiagnosticCode::TurnCpuLimitExceeded,
                cumulative_js_us: 0,
            },
            step_frame_max,
        );
        return ExitCode::SUCCESS;
    }
    if limits.single_js_timeout().is_zero() {
        let _ = write_bounded_frame(
            writer,
            &WorkerToHostFrame::Failed {
                execution_id: Some(execution_id),
                worker_pid,
                kind: WorkerFailureKind::SingleStepCpuTimeout,
                code: ScriptDiagnosticCode::SingleStepCpuLimitExceeded,
                cumulative_js_us: 0,
            },
            step_frame_max,
        );
        return ExitCode::SUCCESS;
    }

    let (rt, ctx, timer, quickjs_init_us) = match init_bounded_runtime_with_clock(&limits, clock) {
        Ok(t) => t,
        Err(code) => {
            let _ = write_bounded_frame(
                writer,
                &WorkerToHostFrame::Failed {
                    execution_id: Some(execution_id),
                    worker_pid,
                    kind: WorkerFailureKind::MemoryLimitExceeded,
                    code,
                    cumulative_js_us: 0,
                },
                step_frame_max,
            );
            return ExitCode::SUCCESS;
        }
    };

    let Ok(input_json) = serde_json::to_string(&input) else {
        let _ = write_bounded_frame(
            writer,
            &WorkerToHostFrame::Failed {
                execution_id: Some(execution_id),
                worker_pid,
                kind: WorkerFailureKind::PayloadLimitExceeded,
                code: ScriptDiagnosticCode::PayloadBoundsExceeded,
                cumulative_js_us: 0,
            },
            step_frame_max,
        );
        return ExitCode::SUCCESS;
    };

    let mut cumulative_js = Duration::ZERO;

    let arm_at = timer.arm(limits.single_js_timeout(), limits.turn_js_timeout());
    let init_res: Result<(Persistent<Function<'static>>, String), CaughtHints> = ctx.with(|ctx| {
        let controller: Object = ctx
            .eval(CONTROLLER_JS.as_bytes())
            .catch(&ctx)
            .map_err(|e| {
                extract_caught_hints(
                    WorkerFailureKind::ModuleLoadError,
                    ScriptDiagnosticCode::ControllerInitFailed,
                    e,
                )
            })?;
        let create_session_fn: Function =
            controller.get("createSession").catch(&ctx).map_err(|e| {
                extract_caught_hints(
                    WorkerFailureKind::ModuleLoadError,
                    ScriptDiagnosticCode::ControllerInitFailed,
                    e,
                )
            })?;

        let main_val = load_module_and_main(&ctx, source)?;
        let step_fn: Function = create_session_fn
            .call((main_val, input_json))
            .catch(&ctx)
            .map_err(|e| {
                extract_caught_hints(
                    WorkerFailureKind::InvalidEntrypoint,
                    ScriptDiagnosticCode::GeneratorCreationFailed,
                    e,
                )
            })?;
        let raw_first: String = step_fn.call(("start", "null")).catch(&ctx).map_err(|e| {
            extract_caught_hints(
                WorkerFailureKind::UncaughtException,
                ScriptDiagnosticCode::UncaughtJsException,
                e,
            )
        })?;
        let saved_fn = Persistent::save(&ctx, step_fn);
        Ok((saved_fn, raw_first))
    });
    let first_elapsed = timer.disarm(arm_at);
    cumulative_js += first_elapsed;
    if let Some((kind, code)) =
        settle_post_disarm_js_budget(first_elapsed, cumulative_js, &timer, &limits)
    {
        let _ = write_bounded_frame(
            writer,
            &WorkerToHostFrame::Failed {
                execution_id: Some(execution_id),
                worker_pid,
                kind,
                code,
                cumulative_js_us: cumulative_js.as_micros() as u64,
            },
            step_frame_max,
        );
        return ExitCode::SUCCESS;
    }

    let (persistent_step_fn, mut current_raw_out) = match init_res {
        Ok(pair) => pair,
        Err(hints) => {
            let (kind, code) = classify_caught_failure(hints, &timer, &rt, &limits);
            let _ = write_bounded_frame(
                writer,
                &WorkerToHostFrame::Failed {
                    execution_id: Some(execution_id),
                    worker_pid,
                    kind,
                    code,
                    cumulative_js_us: cumulative_js.as_micros() as u64,
                },
                step_frame_max,
            );
            return ExitCode::SUCCESS;
        }
    };

    if rt.is_job_pending() {
        let _ = write_bounded_frame(
            writer,
            &WorkerToHostFrame::Failed {
                execution_id: Some(execution_id),
                worker_pid,
                kind: WorkerFailureKind::BackgroundJobForbidden,
                code: ScriptDiagnosticCode::BackgroundMicrotaskForbidden,
                cumulative_js_us: cumulative_js.as_micros() as u64,
            },
            step_frame_max,
        );
        return ExitCode::SUCCESS;
    }

    let mut step_js_us = first_elapsed.as_micros() as u64;
    let mut next_step_seq: u32 = 0;

    loop {
        let cumulative_js_us = cumulative_js.as_micros() as u64;
        let heap_bytes = rt.memory_usage().memory_used_size.max(0) as u64;

        let Ok(parsed) = serde_json::from_str::<RawStepOut>(&current_raw_out) else {
            let _ = write_bounded_frame(
                writer,
                &WorkerToHostFrame::Failed {
                    execution_id: Some(execution_id),
                    worker_pid,
                    kind: WorkerFailureKind::InvalidRequest,
                    code: ScriptDiagnosticCode::InvalidYieldRequest,
                    cumulative_js_us,
                },
                step_frame_max,
            );
            return ExitCode::SUCCESS;
        };

        let pending_req_id: String;
        let pending_seq: u32;

        match parsed {
            RawStepOut::Completed { value } => {
                if validate_value_bounds(&value, &limits).is_err() {
                    let _ = write_bounded_frame(
                        writer,
                        &WorkerToHostFrame::Failed {
                            execution_id: Some(execution_id),
                            worker_pid,
                            kind: WorkerFailureKind::PayloadLimitExceeded,
                            code: ScriptDiagnosticCode::PayloadBoundsExceeded,
                            cumulative_js_us,
                        },
                        step_frame_max,
                    );
                    return ExitCode::SUCCESS;
                }
                let _ = write_bounded_frame(
                    writer,
                    &WorkerToHostFrame::Completed {
                        execution_id,
                        worker_pid,
                        total_yields: next_step_seq,
                        value,
                        quickjs_init_us,
                        step_js_us,
                        cumulative_js_us,
                        quickjs_heap_bytes: heap_bytes,
                    },
                    step_frame_max,
                );
                return ExitCode::SUCCESS;
            }
            RawStepOut::InvalidRequest => {
                let _ = write_bounded_frame(
                    writer,
                    &WorkerToHostFrame::Failed {
                        execution_id: Some(execution_id),
                        worker_pid,
                        kind: WorkerFailureKind::InvalidRequest,
                        code: ScriptDiagnosticCode::InvalidYieldRequest,
                        cumulative_js_us,
                    },
                    step_frame_max,
                );
                return ExitCode::SUCCESS;
            }
            RawStepOut::InvalidReturn => {
                let _ = write_bounded_frame(
                    writer,
                    &WorkerToHostFrame::Failed {
                        execution_id: Some(execution_id),
                        worker_pid,
                        kind: WorkerFailureKind::UncaughtException,
                        code: ScriptDiagnosticCode::InvalidReturnValue,
                        cumulative_js_us,
                    },
                    step_frame_max,
                );
                return ExitCode::SUCCESS;
            }
            RawStepOut::Yielded { request } => {
                if let Err(err) = request.validate(&limits) {
                    let (kind, code) = match err {
                        ProtocolError::PayloadTooLarge { .. }
                        | ProtocolError::DepthExceeded { .. } => (
                            WorkerFailureKind::PayloadLimitExceeded,
                            ScriptDiagnosticCode::PayloadBoundsExceeded,
                        ),
                        _ => (
                            WorkerFailureKind::InvalidRequest,
                            ScriptDiagnosticCode::InvalidYieldRequest,
                        ),
                    };
                    let _ = write_bounded_frame(
                        writer,
                        &WorkerToHostFrame::Failed {
                            execution_id: Some(execution_id),
                            worker_pid,
                            kind,
                            code,
                            cumulative_js_us,
                        },
                        step_frame_max,
                    );
                    return ExitCode::SUCCESS;
                }

                pending_seq = next_step_seq;
                next_step_seq = next_step_seq.saturating_add(1);
                pending_req_id =
                    expected_step_request_id(&execution_id, &request_nonce, pending_seq);

                if write_bounded_frame(
                    writer,
                    &WorkerToHostFrame::Yielded {
                        execution_id: execution_id.clone(),
                        worker_pid,
                        step_seq: pending_seq,
                        request_id: pending_req_id.clone(),
                        request,
                        quickjs_init_us,
                        step_js_us,
                        cumulative_js_us,
                        quickjs_heap_bytes: heap_bytes,
                    },
                    step_frame_max,
                )
                .is_err()
                {
                    return ExitCode::from(4);
                }
            }
        }

        // Wait on stdin for matching ResumeValue / ResumeThrow / Shutdown (0 JS CPU time charged).
        let incoming: HostToWorkerFrame = match read_bounded_frame(reader, step_frame_max) {
            Ok(f) => f,
            Err(ProtocolError::UnexpectedEof) => return ExitCode::SUCCESS,
            Err(_) => {
                let _ = write_bounded_frame(
                    writer,
                    &WorkerToHostFrame::Failed {
                        execution_id: Some(execution_id),
                        worker_pid,
                        kind: WorkerFailureKind::ProtocolViolation,
                        code: ScriptDiagnosticCode::MalformedWireFrame,
                        cumulative_js_us: cumulative_js.as_micros() as u64,
                    },
                    step_frame_max,
                );
                return ExitCode::from(5);
            }
        };

        let (mode, payload_json) = match incoming {
            HostToWorkerFrame::Shutdown => return ExitCode::SUCCESS,
            HostToWorkerFrame::ResumeValue {
                execution_id: rx_exec,
                step_seq: rx_seq,
                request_id: rx_req,
                value,
            } => {
                if rx_exec != execution_id || rx_seq != pending_seq || rx_req != pending_req_id {
                    let _ = write_bounded_frame(
                        writer,
                        &WorkerToHostFrame::Failed {
                            execution_id: Some(execution_id),
                            worker_pid,
                            kind: WorkerFailureKind::ProtocolViolation,
                            code: ScriptDiagnosticCode::EnvelopeMismatch,
                            cumulative_js_us: cumulative_js.as_micros() as u64,
                        },
                        step_frame_max,
                    );
                    return ExitCode::from(6);
                }
                if validate_value_bounds(&value, &limits).is_err() {
                    let _ = write_bounded_frame(
                        writer,
                        &WorkerToHostFrame::Failed {
                            execution_id: Some(execution_id),
                            worker_pid,
                            kind: WorkerFailureKind::PayloadLimitExceeded,
                            code: ScriptDiagnosticCode::PayloadBoundsExceeded,
                            cumulative_js_us: cumulative_js.as_micros() as u64,
                        },
                        step_frame_max,
                    );
                    return ExitCode::from(6);
                }
                let encoded = serde_json::to_string(&value).unwrap_or_else(|_| "null".into());
                ("next", encoded)
            }
            HostToWorkerFrame::ResumeThrow {
                execution_id: rx_exec,
                step_seq: rx_seq,
                request_id: rx_req,
                error,
            } => {
                if rx_exec != execution_id || rx_seq != pending_seq || rx_req != pending_req_id {
                    let _ = write_bounded_frame(
                        writer,
                        &WorkerToHostFrame::Failed {
                            execution_id: Some(execution_id),
                            worker_pid,
                            kind: WorkerFailureKind::ProtocolViolation,
                            code: ScriptDiagnosticCode::EnvelopeMismatch,
                            cumulative_js_us: cumulative_js.as_micros() as u64,
                        },
                        step_frame_max,
                    );
                    return ExitCode::from(6);
                }
                if error.validate(&limits).is_err() {
                    let _ = write_bounded_frame(
                        writer,
                        &WorkerToHostFrame::Failed {
                            execution_id: Some(execution_id),
                            worker_pid,
                            kind: WorkerFailureKind::PayloadLimitExceeded,
                            code: ScriptDiagnosticCode::PayloadBoundsExceeded,
                            cumulative_js_us: cumulative_js.as_micros() as u64,
                        },
                        step_frame_max,
                    );
                    return ExitCode::from(6);
                }
                let encoded = serde_json::to_string(&error).unwrap_or_else(|_| "{}".into());
                ("throw", encoded)
            }
            _ => {
                let _ = write_bounded_frame(
                    writer,
                    &WorkerToHostFrame::Failed {
                        execution_id: Some(execution_id),
                        worker_pid,
                        kind: WorkerFailureKind::ProtocolViolation,
                        code: ScriptDiagnosticCode::UnexpectedResumeFrame,
                        cumulative_js_us: cumulative_js.as_micros() as u64,
                    },
                    step_frame_max,
                );
                return ExitCode::from(6);
            }
        };

        let Some(remaining_turn) = limits
            .turn_js_timeout()
            .checked_sub(cumulative_js)
            .filter(|d| !d.is_zero())
        else {
            let _ = write_bounded_frame(
                writer,
                &WorkerToHostFrame::Failed {
                    execution_id: Some(execution_id),
                    worker_pid,
                    kind: WorkerFailureKind::TurnCpuTimeout,
                    code: ScriptDiagnosticCode::TurnCpuLimitExceeded,
                    cumulative_js_us: cumulative_js.as_micros() as u64,
                },
                step_frame_max,
            );
            return ExitCode::SUCCESS;
        };

        if limits.single_js_timeout().is_zero() {
            let _ = write_bounded_frame(
                writer,
                &WorkerToHostFrame::Failed {
                    execution_id: Some(execution_id),
                    worker_pid,
                    kind: WorkerFailureKind::SingleStepCpuTimeout,
                    code: ScriptDiagnosticCode::SingleStepCpuLimitExceeded,
                    cumulative_js_us: cumulative_js.as_micros() as u64,
                },
                step_frame_max,
            );
            return ExitCode::SUCCESS;
        }

        let step_arm = timer.arm(limits.single_js_timeout(), remaining_turn);
        let step_res: Result<String, CaughtHints> = ctx.with(|ctx| {
            let step_fn = persistent_step_fn
                .clone()
                .restore(&ctx)
                .map_err(|_| CaughtHints {
                    default_kind: WorkerFailureKind::ProtocolViolation,
                    default_code: ScriptDiagnosticCode::ControllerInitFailed,
                    looks_like_oom: false,
                    looks_like_stack_overflow: false,
                })?;
            step_fn.call((mode, payload_json)).catch(&ctx).map_err(|e| {
                extract_caught_hints(
                    WorkerFailureKind::UncaughtException,
                    ScriptDiagnosticCode::UncaughtJsException,
                    e,
                )
            })
        });
        let elapsed = timer.disarm(step_arm);
        cumulative_js += elapsed;
        step_js_us = elapsed.as_micros() as u64;
        if let Some((kind, code)) =
            settle_post_disarm_js_budget(elapsed, cumulative_js, &timer, &limits)
        {
            let _ = write_bounded_frame(
                writer,
                &WorkerToHostFrame::Failed {
                    execution_id: Some(execution_id),
                    worker_pid,
                    kind,
                    code,
                    cumulative_js_us: cumulative_js.as_micros() as u64,
                },
                step_frame_max,
            );
            return ExitCode::SUCCESS;
        }

        let raw_next = match step_res {
            Ok(raw) => raw,
            Err(hints) => {
                let (kind, code) = classify_caught_failure(hints, &timer, &rt, &limits);
                let _ = write_bounded_frame(
                    writer,
                    &WorkerToHostFrame::Failed {
                        execution_id: Some(execution_id),
                        worker_pid,
                        kind,
                        code,
                        cumulative_js_us: cumulative_js.as_micros() as u64,
                    },
                    step_frame_max,
                );
                return ExitCode::SUCCESS;
            }
        };

        if rt.is_job_pending() {
            let _ = write_bounded_frame(
                writer,
                &WorkerToHostFrame::Failed {
                    execution_id: Some(execution_id),
                    worker_pid,
                    kind: WorkerFailureKind::BackgroundJobForbidden,
                    code: ScriptDiagnosticCode::BackgroundMicrotaskForbidden,
                    cumulative_js_us: cumulative_js.as_micros() as u64,
                },
                step_frame_max,
            );
            return ExitCode::SUCCESS;
        }

        current_raw_out = raw_next;
    }
}

#[cfg(test)]
mod tests;
