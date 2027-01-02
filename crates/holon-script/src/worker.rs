use crate::limits::ScriptLimits;
use crate::protocol::{
    read_bounded_frame, validate_value_bounds, write_bounded_frame, HostToWorkerFrame,
    ProtocolError, ScriptRequest, WorkerFailureKind, WorkerToHostFrame,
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

  const normalizeJsonSafe = (val, allowUndefinedAsNull, label) => {
    if (val === undefined) {
      if (allowUndefinedAsNull) {
        return null;
      }
      throw new TypeError(label + " cannot be undefined");
    }
    if (typeof val === "function" || typeof val === "symbol" || typeof val === "bigint") {
      throw new TypeError(label + " must be JSON-serializable");
    }
    let encoded;
    try {
      encoded = JSON.stringify(val, (_k, v) => {
        if (typeof v === "number" && !Number.isFinite(v)) {
          throw new TypeError(label + " cannot contain NaN or Infinity");
        }
        if (typeof v === "bigint" || typeof v === "function" || typeof v === "symbol") {
          throw new TypeError(label + " contains non-JSON type");
        }
        return v;
      });
    } catch (err) {
      throw new TypeError(
        label + " serialization failed: " + (err && err.message ? err.message : String(err))
      );
    }
    if (encoded === undefined) {
      if (allowUndefinedAsNull) {
        return null;
      }
      throw new TypeError(label + " serialized to undefined");
    }
    return JSON.parse(encoded);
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
      return {
        ok: false,
        detail: "module must export `function* main(self, input)` (missing or non-function `main`)"
      };
    }
    const tag = Object.prototype.toString.call(mainVal);
    if (mainVal.constructor !== GEN_FN_CONSTRUCTOR || tag !== "[object GeneratorFunction]") {
      return {
        ok: false,
        detail: "`main` must be a synchronous generator (`export function* main(self, input)`), got " + tag
      };
    }
    return { ok: true };
  };

  const formatStepResult = (step) => {
    if (!step || typeof step !== "object") {
      return JSON.stringify({
        state: "invalid_request",
        detail: "generator step did not return an iterator result object"
      });
    }

    if (step.done) {
      let clean;
      try {
        clean = normalizeJsonSafe(step.value, true, "generator return value");
      } catch (err) {
        return JSON.stringify({
          state: "invalid_return",
          detail: err && err.message ? err.message : String(err)
        });
      }
      return JSON.stringify({
        state: "completed",
        value: clean
      });
    }

    const yielded = step.value;
    if (!yielded || typeof yielded !== "object" || yielded[REQUEST_TAG] !== true) {
      return JSON.stringify({
        state: "invalid_request",
        detail: "generator may only `yield self.think(input)` or `yield self.tool(name, args)`"
      });
    }

    if (yielded.kind === "think") {
      if (!yielded.hasArg || yielded.rawInput === undefined) {
        return JSON.stringify({
          state: "invalid_request",
          detail: "`self.think(input)` requires a defined JSON-serializable input argument"
        });
      }
      let cleanInput;
      try {
        cleanInput = normalizeJsonSafe(yielded.rawInput, false, "self.think input");
      } catch (err) {
        return JSON.stringify({
          state: "invalid_request",
          detail: err && err.message ? err.message : String(err)
        });
      }
      return JSON.stringify({
        state: "yielded",
        request: {
          kind: "think",
          input: cleanInput
        }
      });
    }

    if (yielded.kind === "tool") {
      if (!yielded.hasName || typeof yielded.rawName !== "string" || yielded.rawName.trim().length === 0) {
        return JSON.stringify({
          state: "invalid_request",
          detail: "`self.tool(name, args)` requires a non-empty string tool name"
        });
      }
      if (yielded.rawArgs === null || typeof yielded.rawArgs !== "object" || Array.isArray(yielded.rawArgs)) {
        return JSON.stringify({
          state: "invalid_request",
          detail: "`self.tool(name, args)` requires `args` to be a plain JSON object"
        });
      }
      let cleanArgs;
      try {
        cleanArgs = normalizeJsonSafe(yielded.rawArgs, false, "self.tool args");
      } catch (err) {
        return JSON.stringify({
          state: "invalid_request",
          detail: err && err.message ? err.message : String(err)
        });
      }
      return JSON.stringify({
        state: "yielded",
        request: {
          kind: "tool",
          name: yielded.rawName,
          args: cleanArgs
        }
      });
    }

    return JSON.stringify({
      state: "invalid_request",
      detail: "unknown request descriptor kind"
    });
  };

  return {
    checkExport(mainVal) {
      return JSON.stringify(validateEntry(mainVal));
    },
    createSession(mainVal, inputJson) {
      const check = validateEntry(mainVal);
      if (!check.ok) {
        throw new TypeError(check.detail);
      }
      const frozenInput = deepFreeze(JSON.parse(inputJson));
      const gen = mainVal(selfApi, frozenInput);
      const genTag = Object.prototype.toString.call(gen);
      if (!gen || typeof gen.next !== "function" || typeof gen.throw !== "function" || genTag !== "[object Generator]") {
        throw new TypeError("`main(self, input)` did not return a synchronous Generator");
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
        throw new Error("unknown generator step mode: " + mode);
      };
    }
  };
})()
"#;

#[derive(Debug, Deserialize)]
struct EntryCheckOut {
    ok: bool,
    #[serde(default)]
    detail: String,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
enum RawStepOut {
    Yielded { request: ScriptRequest },
    Completed { value: Value },
    InvalidRequest { detail: String },
    InvalidReturn { detail: String },
}

struct JsTimerGate {
    epoch: Instant,
    /// `u64::MAX` means QuickJS is idle (no deadline armed).
    deadline_ns: AtomicU64,
    single_step_timed_out: AtomicBool,
    turn_total_timed_out: AtomicBool,
    step_capped_by_turn: AtomicBool,
}

impl JsTimerGate {
    fn new() -> Self {
        Self {
            epoch: Instant::now(),
            deadline_ns: AtomicU64::new(u64::MAX),
            single_step_timed_out: AtomicBool::new(false),
            turn_total_timed_out: AtomicBool::new(false),
            step_capped_by_turn: AtomicBool::new(false),
        }
    }

    fn now_ns(&self) -> u64 {
        self.epoch.elapsed().as_nanos().min(u64::MAX as u128 - 1) as u64
    }

    fn arm(&self, single_budget: Duration, remaining_turn_budget: Duration) -> Instant {
        self.single_step_timed_out.store(false, Ordering::SeqCst);
        self.turn_total_timed_out.store(false, Ordering::SeqCst);
        let capped_by_turn = remaining_turn_budget < single_budget;
        self.step_capped_by_turn
            .store(capped_by_turn, Ordering::SeqCst);
        let effective = single_budget.min(remaining_turn_budget);
        let start = Instant::now();
        let deadline_ns = self
            .now_ns()
            .saturating_add(effective.as_nanos().min(u64::MAX as u128 / 2) as u64);
        self.deadline_ns.store(deadline_ns, Ordering::SeqCst);
        start
    }

    fn disarm(&self, step_start: Instant) -> Duration {
        self.deadline_ns.store(u64::MAX, Ordering::SeqCst);
        step_start.elapsed()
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

struct CaughtFailure {
    default_kind: WorkerFailureKind,
    message: String,
    is_null_val: bool,
}

fn extract_caught_error(default_kind: WorkerFailureKind, caught: CaughtError<'_>) -> CaughtFailure {
    let is_null_val = matches!(&caught, CaughtError::Value(v) if v.is_null());
    let message = match &caught {
        CaughtError::Exception(ex) => {
            let msg = ex.message().unwrap_or_default();
            let stack = ex.stack().unwrap_or_default();
            format!("{} {}", msg.trim(), stack.trim())
                .trim()
                .to_string()
        }
        CaughtError::Value(val) => format!("thrown non-Error value ({:?})", val.type_of()),
        CaughtError::Error(err) => format!("QuickJS runtime error: {}", err),
    };
    CaughtFailure {
        default_kind,
        message,
        is_null_val,
    }
}

/// Must only be called OUTSIDE `Context::with(...)` so `Runtime`'s internal `RefCell` is free.
fn classify_caught_failure(
    caught: CaughtFailure,
    timer: &JsTimerGate,
    rt: &Runtime,
    limits: &ScriptLimits,
) -> (WorkerFailureKind, String) {
    if timer.turn_total_timed_out.load(Ordering::SeqCst) {
        return (
            WorkerFailureKind::TurnCpuTimeout,
            format!(
                "cumulative turn JS execution exceeded {} ms limit",
                limits.max_turn_js_ms
            ),
        );
    }
    if timer.single_step_timed_out.load(Ordering::SeqCst) {
        return (
            WorkerFailureKind::SingleStepCpuTimeout,
            format!(
                "single-step JS execution exceeded {} ms limit",
                limits.max_single_js_ms
            ),
        );
    }

    let lower = caught.message.to_lowercase();
    let mem_used = rt.memory_usage().memory_used_size.max(0) as usize;
    let near_heap_cap = limits.js_heap_limit_bytes > 0
        && mem_used.saturating_add(131_072) >= limits.js_heap_limit_bytes;
    if lower.contains("out of memory")
        || caught.is_null_val
        || (lower.contains("allocation") && near_heap_cap)
    {
        return (
            WorkerFailureKind::MemoryLimitExceeded,
            format!(
                "QuickJS heap ceiling ({} bytes) exceeded",
                limits.js_heap_limit_bytes
            ),
        );
    }

    if lower.contains("stack overflow") || lower.contains("maximum call stack size exceeded") {
        return (
            WorkerFailureKind::StackLimitExceeded,
            format!(
                "QuickJS stack ceiling ({} bytes) exceeded",
                limits.js_stack_limit_bytes
            ),
        );
    }

    (
        caught.default_kind,
        if caught.message.is_empty() {
            "QuickJS evaluation failed".to_string()
        } else {
            caught.message
        },
    )
}

/// Entrypoint for the isolated QuickJS child process (`holon __holon-script-worker`).
pub fn run_stdio_worker() -> ExitCode {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut reader = BufReader::new(stdin.lock());
    let mut writer = BufWriter::new(stdout.lock());

    let default_limits = ScriptLimits::default();
    let first_frame: HostToWorkerFrame =
        match read_bounded_frame(&mut reader, default_limits.max_frame_bytes.max(512 * 1024)) {
            Ok(f) => f,
            Err(ProtocolError::UnexpectedEof) => return ExitCode::SUCCESS,
            Err(err) => {
                let _ = write_bounded_frame(
                    &mut writer,
                    &WorkerToHostFrame::Failed {
                        execution_id: None,
                        worker_pid: std::process::id(),
                        kind: WorkerFailureKind::ProtocolViolation,
                        detail: err.to_string(),
                        cumulative_js_us: 0,
                    },
                    default_limits.max_frame_bytes,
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
            let _ = write_bounded_frame(&mut writer, &reply, limits.max_frame_bytes);
            ExitCode::SUCCESS
        }
        HostToWorkerFrame::StartTurn {
            execution_id,
            source,
            input,
            limits,
        } => handle_resident_turn_loop(
            execution_id,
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
                    detail: "worker expected StartTurn or ValidateCandidate as initial frame"
                        .to_string(),
                    cumulative_js_us: 0,
                },
                default_limits.max_frame_bytes,
            );
            ExitCode::from(3)
        }
    }
}

fn init_bounded_runtime(
    limits: &ScriptLimits,
) -> Result<(Runtime, Context, Arc<JsTimerGate>, u64), String> {
    let init_start = Instant::now();
    let rt = Runtime::new().map_err(|e| format!("QuickJS Runtime::new failed: {}", e))?;
    rt.set_memory_limit(limits.js_heap_limit_bytes);
    rt.set_max_stack_size(limits.js_stack_limit_bytes);

    let timer = Arc::new(JsTimerGate::new());
    let timer_hook = Arc::clone(&timer);
    rt.set_interrupt_handler(Some(Box::new(move || timer_hook.poll_interrupt())));

    let ctx = Context::full(&rt).map_err(|e| format!("QuickJS Context::full failed: {}", e))?;
    let init_us = init_start.elapsed().as_micros() as u64;
    Ok((rt, ctx, timer, init_us))
}

fn load_module_and_main<'js>(ctx: &Ctx<'js>, source: &str) -> Result<JsValue<'js>, CaughtFailure> {
    let clean_src = source.strip_prefix('\u{feff}').unwrap_or(source);
    let declared = Module::declare(ctx.clone(), "program.mjs", clean_src)
        .catch(ctx)
        .map_err(|e| extract_caught_error(WorkerFailureKind::ModuleLoadError, e))?;
    let (evaluated, promise) = declared
        .eval()
        .catch(ctx)
        .map_err(|e| extract_caught_error(WorkerFailureKind::ModuleLoadError, e))?;

    match promise.state() {
        PromiseState::Resolved => {}
        PromiseState::Pending => {
            return Err(CaughtFailure {
                default_kind: WorkerFailureKind::BackgroundJobForbidden,
                message: "top-level await / pending module Promise is forbidden".to_string(),
                is_null_val: false,
            });
        }
        PromiseState::Rejected => {
            let err = promise
                .finish::<()>()
                .catch(ctx)
                .err()
                .map(|e| extract_caught_error(WorkerFailureKind::ModuleLoadError, e))
                .unwrap_or(CaughtFailure {
                    default_kind: WorkerFailureKind::ModuleLoadError,
                    message: "module evaluation rejected".to_string(),
                    is_null_val: false,
                });
            return Err(err);
        }
    }

    evaluated
        .get("main")
        .catch(ctx)
        .map_err(|e| extract_caught_error(WorkerFailureKind::InvalidEntrypoint, e))
}

fn handle_validate_candidate(
    request_id: String,
    source: &str,
    limits: &ScriptLimits,
) -> WorkerToHostFrame {
    let worker_pid = std::process::id();
    if source.len() > limits.max_program_bytes {
        return WorkerToHostFrame::CandidateInvalid {
            request_id,
            kind: WorkerFailureKind::PayloadLimitExceeded,
            detail: format!(
                "program source ({} bytes) exceeds max_program_bytes ({})",
                source.len(),
                limits.max_program_bytes
            ),
        };
    }

    let (rt, ctx, timer, quickjs_init_us) = match init_bounded_runtime(limits) {
        Ok(t) => t,
        Err(detail) => {
            return WorkerToHostFrame::CandidateInvalid {
                request_id,
                kind: WorkerFailureKind::MemoryLimitExceeded,
                detail,
            };
        }
    };

    let arm_at = timer.arm(limits.single_js_timeout(), limits.turn_js_timeout());
    let eval_res: Result<String, CaughtFailure> = ctx.with(|ctx| {
        let controller: Object = ctx
            .eval(CONTROLLER_JS.as_bytes())
            .catch(&ctx)
            .map_err(|e| extract_caught_error(WorkerFailureKind::ModuleLoadError, e))?;
        let check_fn: Function = controller
            .get("checkExport")
            .catch(&ctx)
            .map_err(|e| extract_caught_error(WorkerFailureKind::ModuleLoadError, e))?;

        let main_val = load_module_and_main(&ctx, source)?;
        check_fn
            .call((main_val,))
            .catch(&ctx)
            .map_err(|e| extract_caught_error(WorkerFailureKind::InvalidEntrypoint, e))
    });
    let validate_elapsed = timer.disarm(arm_at);

    // Now outside `ctx.with(...)`, so `rt` RefCell is free for `is_job_pending` & `memory_usage`.
    let raw_check = match eval_res {
        Ok(s) => s,
        Err(caught) => {
            let (kind, detail) = classify_caught_failure(caught, &timer, &rt, limits);
            return WorkerToHostFrame::CandidateInvalid {
                request_id,
                kind,
                detail,
            };
        }
    };

    if rt.is_job_pending() {
        return WorkerToHostFrame::CandidateInvalid {
            request_id,
            kind: WorkerFailureKind::BackgroundJobForbidden,
            detail: "background Promise microtasks are forbidden during candidate validation"
                .to_string(),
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
        Ok(parsed) => WorkerToHostFrame::CandidateInvalid {
            request_id,
            kind: WorkerFailureKind::InvalidEntrypoint,
            detail: parsed.detail,
        },
        Err(e) => WorkerToHostFrame::CandidateInvalid {
            request_id,
            kind: WorkerFailureKind::InvalidEntrypoint,
            detail: e.to_string(),
        },
    }
}

fn handle_resident_turn_loop<R: io::Read, W: io::Write>(
    execution_id: String,
    source: &str,
    input: Value,
    limits: ScriptLimits,
    reader: &mut R,
    writer: &mut W,
) -> ExitCode {
    let worker_pid = std::process::id();

    if source.len() > limits.max_program_bytes {
        let _ = write_bounded_frame(
            writer,
            &WorkerToHostFrame::Failed {
                execution_id: Some(execution_id),
                worker_pid,
                kind: WorkerFailureKind::PayloadLimitExceeded,
                detail: format!(
                    "program source ({} bytes) exceeds max_program_bytes ({})",
                    source.len(),
                    limits.max_program_bytes
                ),
                cumulative_js_us: 0,
            },
            limits.max_frame_bytes,
        );
        return ExitCode::SUCCESS;
    }

    if let Err(err) = validate_value_bounds(&input, &limits) {
        let _ = write_bounded_frame(
            writer,
            &WorkerToHostFrame::Failed {
                execution_id: Some(execution_id),
                worker_pid,
                kind: WorkerFailureKind::PayloadLimitExceeded,
                detail: err.to_string(),
                cumulative_js_us: 0,
            },
            limits.max_frame_bytes,
        );
        return ExitCode::SUCCESS;
    }

    let (rt, ctx, timer, quickjs_init_us) = match init_bounded_runtime(&limits) {
        Ok(t) => t,
        Err(detail) => {
            let _ = write_bounded_frame(
                writer,
                &WorkerToHostFrame::Failed {
                    execution_id: Some(execution_id),
                    worker_pid,
                    kind: WorkerFailureKind::MemoryLimitExceeded,
                    detail,
                    cumulative_js_us: 0,
                },
                limits.max_frame_bytes,
            );
            return ExitCode::SUCCESS;
        }
    };

    let input_json = match serde_json::to_string(&input) {
        Ok(s) => s,
        Err(e) => {
            let _ = write_bounded_frame(
                writer,
                &WorkerToHostFrame::Failed {
                    execution_id: Some(execution_id),
                    worker_pid,
                    kind: WorkerFailureKind::PayloadLimitExceeded,
                    detail: e.to_string(),
                    cumulative_js_us: 0,
                },
                limits.max_frame_bytes,
            );
            return ExitCode::SUCCESS;
        }
    };

    let mut cumulative_js = Duration::ZERO;

    // Initial load + Generator creation + first `next()`, saving live step closure via `Persistent`.
    let arm_at = timer.arm(limits.single_js_timeout(), limits.turn_js_timeout());
    let init_res: Result<(Persistent<Function<'static>>, String), CaughtFailure> =
        ctx.with(|ctx| {
            let controller: Object = ctx
                .eval(CONTROLLER_JS.as_bytes())
                .catch(&ctx)
                .map_err(|e| extract_caught_error(WorkerFailureKind::ModuleLoadError, e))?;
            let create_session_fn: Function = controller
                .get("createSession")
                .catch(&ctx)
                .map_err(|e| extract_caught_error(WorkerFailureKind::ModuleLoadError, e))?;

            let main_val = load_module_and_main(&ctx, source)?;
            let step_fn: Function = create_session_fn
                .call((main_val, input_json))
                .catch(&ctx)
                .map_err(|e| extract_caught_error(WorkerFailureKind::InvalidEntrypoint, e))?;
            let raw_first: String = step_fn
                .call(("start", "null"))
                .catch(&ctx)
                .map_err(|e| extract_caught_error(WorkerFailureKind::UncaughtException, e))?;
            let saved_fn = Persistent::save(&ctx, step_fn);
            Ok((saved_fn, raw_first))
        });
    let first_elapsed = timer.disarm(arm_at);
    cumulative_js += first_elapsed;

    let (persistent_step_fn, mut current_raw_out) = match init_res {
        Ok(pair) => pair,
        Err(caught) => {
            let (kind, detail) = classify_caught_failure(caught, &timer, &rt, &limits);
            let _ = write_bounded_frame(
                writer,
                &WorkerToHostFrame::Failed {
                    execution_id: Some(execution_id),
                    worker_pid,
                    kind,
                    detail,
                    cumulative_js_us: cumulative_js.as_micros() as u64,
                },
                limits.max_frame_bytes,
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
                detail:
                    "background Promise microtasks are forbidden in synchronous Generator turns"
                        .to_string(),
                cumulative_js_us: cumulative_js.as_micros() as u64,
            },
            limits.max_frame_bytes,
        );
        return ExitCode::SUCCESS;
    }

    let mut step_js_us = first_elapsed.as_micros() as u64;
    let mut next_step_seq: u32 = 0;

    loop {
        let cumulative_js_us = cumulative_js.as_micros() as u64;
        let heap_bytes = rt.memory_usage().memory_used_size.max(0) as u64;

        let parsed: RawStepOut = match serde_json::from_str(&current_raw_out) {
            Ok(p) => p,
            Err(e) => {
                let _ = write_bounded_frame(
                    writer,
                    &WorkerToHostFrame::Failed {
                        execution_id: Some(execution_id),
                        worker_pid,
                        kind: WorkerFailureKind::InvalidRequest,
                        detail: format!("failed to parse step output: {}", e),
                        cumulative_js_us,
                    },
                    limits.max_frame_bytes,
                );
                return ExitCode::SUCCESS;
            }
        };

        let pending_req_id: String;
        let pending_seq: u32;

        match parsed {
            RawStepOut::Completed { value } => {
                if let Err(err) = validate_value_bounds(&value, &limits) {
                    let _ = write_bounded_frame(
                        writer,
                        &WorkerToHostFrame::Failed {
                            execution_id: Some(execution_id),
                            worker_pid,
                            kind: WorkerFailureKind::PayloadLimitExceeded,
                            detail: err.to_string(),
                            cumulative_js_us,
                        },
                        limits.max_frame_bytes,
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
                    limits.max_frame_bytes,
                );
                return ExitCode::SUCCESS;
            }
            RawStepOut::InvalidRequest { detail } => {
                let _ = write_bounded_frame(
                    writer,
                    &WorkerToHostFrame::Failed {
                        execution_id: Some(execution_id),
                        worker_pid,
                        kind: WorkerFailureKind::InvalidRequest,
                        detail,
                        cumulative_js_us,
                    },
                    limits.max_frame_bytes,
                );
                return ExitCode::SUCCESS;
            }
            RawStepOut::InvalidReturn { detail } => {
                let _ = write_bounded_frame(
                    writer,
                    &WorkerToHostFrame::Failed {
                        execution_id: Some(execution_id),
                        worker_pid,
                        kind: WorkerFailureKind::UncaughtException,
                        detail,
                        cumulative_js_us,
                    },
                    limits.max_frame_bytes,
                );
                return ExitCode::SUCCESS;
            }
            RawStepOut::Yielded { request } => {
                if let Err(err) = request.validate(&limits) {
                    let kind = match err {
                        ProtocolError::PayloadTooLarge { .. }
                        | ProtocolError::DepthExceeded { .. } => {
                            WorkerFailureKind::PayloadLimitExceeded
                        }
                        _ => WorkerFailureKind::InvalidRequest,
                    };
                    let _ = write_bounded_frame(
                        writer,
                        &WorkerToHostFrame::Failed {
                            execution_id: Some(execution_id),
                            worker_pid,
                            kind,
                            detail: err.to_string(),
                            cumulative_js_us,
                        },
                        limits.max_frame_bytes,
                    );
                    return ExitCode::SUCCESS;
                }

                pending_seq = next_step_seq;
                next_step_seq = next_step_seq.saturating_add(1);
                pending_req_id = format!("{}:req:{}", execution_id, pending_seq);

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
                    limits.max_frame_bytes,
                )
                .is_err()
                {
                    return ExitCode::from(4);
                }
            }
        }

        // Wait on stdin for the single matching ResumeValue / ResumeThrow / Shutdown frame.
        // Timer is disarmed during blocking pipe wait, so slow host responses consume 0 JS time.
        let incoming: HostToWorkerFrame = match read_bounded_frame(reader, limits.max_frame_bytes) {
            Ok(f) => f,
            Err(ProtocolError::UnexpectedEof) => return ExitCode::SUCCESS,
            Err(err) => {
                let _ = write_bounded_frame(
                    writer,
                    &WorkerToHostFrame::Failed {
                        execution_id: Some(execution_id),
                        worker_pid,
                        kind: WorkerFailureKind::ProtocolViolation,
                        detail: err.to_string(),
                        cumulative_js_us: cumulative_js.as_micros() as u64,
                    },
                    limits.max_frame_bytes,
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
                    let detail = format!(
                        "mismatched resume envelope (expected {}/{}/{}, got {}/{}/{})",
                        execution_id, pending_seq, pending_req_id, rx_exec, rx_seq, rx_req
                    );
                    let _ = write_bounded_frame(
                        writer,
                        &WorkerToHostFrame::Failed {
                            execution_id: Some(execution_id),
                            worker_pid,
                            kind: WorkerFailureKind::ProtocolViolation,
                            detail,
                            cumulative_js_us: cumulative_js.as_micros() as u64,
                        },
                        limits.max_frame_bytes,
                    );
                    return ExitCode::from(6);
                }
                if let Err(err) = validate_value_bounds(&value, &limits) {
                    let _ = write_bounded_frame(
                        writer,
                        &WorkerToHostFrame::Failed {
                            execution_id: Some(execution_id),
                            worker_pid,
                            kind: WorkerFailureKind::PayloadLimitExceeded,
                            detail: err.to_string(),
                            cumulative_js_us: cumulative_js.as_micros() as u64,
                        },
                        limits.max_frame_bytes,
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
                            detail: "mismatched ResumeThrow envelope".to_string(),
                            cumulative_js_us: cumulative_js.as_micros() as u64,
                        },
                        limits.max_frame_bytes,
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
                        detail: "unexpected HostToWorkerFrame while suspended".to_string(),
                        cumulative_js_us: cumulative_js.as_micros() as u64,
                    },
                    limits.max_frame_bytes,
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
                    detail: format!(
                        "cumulative turn JS execution exceeded {} ms limit",
                        limits.max_turn_js_ms
                    ),
                    cumulative_js_us: cumulative_js.as_micros() as u64,
                },
                limits.max_frame_bytes,
            );
            return ExitCode::SUCCESS;
        };

        let step_arm = timer.arm(limits.single_js_timeout(), remaining_turn);
        let step_res: Result<String, CaughtFailure> = ctx.with(|ctx| {
            let step_fn = persistent_step_fn
                .clone()
                .restore(&ctx)
                .map_err(|e| CaughtFailure {
                    default_kind: WorkerFailureKind::ProtocolViolation,
                    message: e.to_string(),
                    is_null_val: false,
                })?;
            step_fn
                .call((mode, payload_json))
                .catch(&ctx)
                .map_err(|e| extract_caught_error(WorkerFailureKind::UncaughtException, e))
        });
        let elapsed = timer.disarm(step_arm);
        cumulative_js += elapsed;
        step_js_us = elapsed.as_micros() as u64;

        let raw_next = match step_res {
            Ok(raw) => raw,
            Err(caught) => {
                let (kind, detail) = classify_caught_failure(caught, &timer, &rt, &limits);
                let _ = write_bounded_frame(
                    writer,
                    &WorkerToHostFrame::Failed {
                        execution_id: Some(execution_id),
                        worker_pid,
                        kind,
                        detail,
                        cumulative_js_us: cumulative_js.as_micros() as u64,
                    },
                    limits.max_frame_bytes,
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
                    detail:
                        "background Promise microtasks are forbidden in synchronous Generator turns"
                            .to_string(),
                    cumulative_js_us: cumulative_js.as_micros() as u64,
                },
                limits.max_frame_bytes,
            );
            return ExitCode::SUCCESS;
        }

        current_raw_out = raw_next;
    }
}
