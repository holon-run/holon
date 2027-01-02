use crate::driver::{
    BudgetConsumption, BudgetLimitKind, DriverDispatchOutcome, DriverSubmission, PermissionTarget,
    SharedPermissions, SideEffectClass, TurnBudget, TurnDriver,
};
use crate::limits::ScriptLimits;
use crate::protocol::{
    expected_step_request_id, validate_value_bounds, DiagnosticPhase, HostToWorkerFrame,
    ProtocolError, RecoverableErrorPayload, ScriptDiagnosticCode, ScriptRequest, WorkerFailureKind,
    WorkerToHostFrame,
};
use crate::subprocess::{
    sample_proc_memory, CancellationToken, ProcMemorySample, ReapStatus, WorkerExecutable,
    WorkerSubprocess, WorkerTransportError,
};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fmt;
use std::fs::File;
use std::io::Read;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use thiserror::Error;

static NEXT_EXECUTION_SEQ: AtomicU64 = AtomicU64::new(1);

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(&mut out, "{:02x}", b);
    }
    out
}

fn generate_nonce_hex() -> String {
    let mut buf = [0u8; 16];
    if let Ok(mut f) = File::open("/dev/urandom") {
        if f.read_exact(&mut buf).is_ok() {
            let mut out = String::with_capacity(32);
            for b in buf {
                use std::fmt::Write;
                let _ = write!(&mut out, "{:02x}", b);
            }
            return out;
        }
    }
    let mut hasher = Sha256::new();
    hasher.update(std::process::id().to_le_bytes());
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    hasher.update(nanos.to_le_bytes());
    hasher.update(
        NEXT_EXECUTION_SEQ
            .fetch_add(1, Ordering::SeqCst)
            .to_le_bytes(),
    );
    let digest = hasher.finalize();
    sha256_hex(&digest)[..32].to_string()
}

/// Validated immutable Program snapshot stored in memory.
#[derive(Clone)]
pub struct VerifiedProgram {
    pub version: u64,
    pub source: Arc<str>,
    pub source_sha256: String,
    pub validate_quickjs_init_us: u64,
    pub validate_js_us: u64,
}

impl fmt::Debug for VerifiedProgram {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VerifiedProgram")
            .field("version", &self.version)
            .field("source_bytes", &self.source.len())
            .field("source_sha256", &self.source_sha256)
            .field("validate_quickjs_init_us", &self.validate_quickjs_init_us)
            .field("validate_js_us", &self.validate_js_us)
            .finish()
    }
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum CandidateRejectError {
    #[error("program source size ({actual} bytes) exceeds max_program_bytes ({max})")]
    SourceTooLarge { actual: usize, max: usize },
    #[error("candidate failed isolated worker validation in {phase:?} ({kind:?} / {code:?})")]
    InvalidProgram {
        phase: DiagnosticPhase,
        kind: WorkerFailureKind,
        code: ScriptDiagnosticCode,
    },
    #[error("candidate validation worker failed or timed out: {0:?}")]
    WorkerFailure(WorkerTransportError),
}

/// Controlled termination reasons containing only fixed phase/category enums and numeric fields
/// (never wire frames, raw inputs, source text, model answers, credentials, or JS stacks).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerminationReason {
    Cancelled,
    PermissionDenied {
        step_seq: u32,
        target: PermissionTarget,
    },
    BudgetExhausted {
        step_seq: u32,
        limit_kind: BudgetLimitKind,
    },
    YieldLimitExceeded {
        step_seq: u32,
        max_yields: u32,
    },
    UncertainWriteOutcome {
        step_seq: u32,
    },
    InvalidDriverResponse {
        step_seq: u32,
        error: ProtocolError,
    },
    ScriptFailure {
        phase: DiagnosticPhase,
        kind: WorkerFailureKind,
        code: ScriptDiagnosticCode,
    },
    InvalidInput(ProtocolError),
    WorkerTransport(WorkerTransportError),
    DriverWaitTimeout {
        step_seq: u32,
        timeout_ms: u64,
    },
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TurnTelemetry {
    pub execution_id: String,
    pub program_version: u64,
    pub worker_pid: Option<u32>,
    pub worker_reap_status: Option<ReapStatus>,
    pub quickjs_init_us: u64,
    pub cumulative_js_us: u64,
    pub host_total_us: u64,
    pub yield_count: u32,
    pub mutating_dispatches: u32,
    pub peak_quickjs_heap_bytes: u64,
    pub proc_memory: ProcMemorySample,
    pub budget_used: BudgetConsumption,
}

/// Final outcome of a single Program turn execution.
#[derive(Debug, Clone, PartialEq)]
pub enum TurnOutcome {
    Completed {
        candidate_value: Value,
        telemetry: TurnTelemetry,
    },
    Terminated {
        reason: TerminationReason,
        /// `false` once any mutating request was dispatched, any write outcome is uncertain,
        /// or an automatic driver produced an invalid/over-depth response.
        fallback_to_default_allowed: bool,
        telemetry: TurnTelemetry,
    },
}

impl TurnOutcome {
    pub fn telemetry(&self) -> &TurnTelemetry {
        match self {
            Self::Completed { telemetry, .. } | Self::Terminated { telemetry, .. } => telemetry,
        }
    }
}

/// Ticket representing the single in-flight request emitted by a suspended Generator step.
#[derive(Debug, Clone, PartialEq)]
pub struct PendingRequestTicket {
    pub execution_id: String,
    pub step_seq: u32,
    pub request_id: String,
    pub request: ScriptRequest,
}

/// Response envelope submitted back to `TurnSession::submit_response`.
#[derive(Debug, Clone)]
pub struct SessionResponse {
    pub execution_id: String,
    pub step_seq: u32,
    pub request_id: String,
    pub payload: SessionResponsePayload,
}

#[derive(Debug, Clone)]
pub enum SessionResponsePayload {
    Value(Value),
    RecoverableError(RecoverableErrorPayload),
}

/// Rejection error for manual `TurnSession::submit_response`.
///
/// Out-of-order, duplicate, cross-execution, or oversized responses do NOT advance the Generator
/// and do NOT reset the pending ticket's absolute `max_driver_wait_ms` deadline. Submitting an
/// expired response returns `TicketExpired` after terminating and reaping the session as
/// `TerminationReason::DriverWaitTimeout`.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum ResponseRejectError {
    #[error("execution is already finished or terminated; late response ignored")]
    SessionNotPending,
    #[error("pending request ticket at step {step_seq} expired after {timeout_ms}ms; session terminated and worker reaped")]
    TicketExpired { step_seq: u32, timeout_ms: u64 },
    #[error("cross-execution response rejected")]
    ExecutionMismatch,
    #[error("duplicate, stale, or out-of-order response step (expected step {expected_step}, got {actual_step})")]
    StepOrIdMismatch {
        expected_step: u32,
        actual_step: u32,
    },
    #[error("response payload violated size or depth bounds: {0}")]
    InvalidPayloadBounds(ProtocolError),
}

#[derive(Debug, Clone, PartialEq)]
pub enum SessionStep {
    Pending(PendingRequestTicket),
    Finished(TurnOutcome),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SessionDriveMode {
    /// Step-by-step harness API (`ProgramHost::start_session` / `TurnSession::start`) for
    /// deterministic protocol testing or custom external drivers. Handing a mutating ticket across
    /// this boundary conservatively forbids default fallback immediately (without inflating
    /// `mutating_dispatches` until a response is actually accepted).
    ManualHarness,
    /// Host-driven automatic turn execution (`ProgramHost::run_turn`).
    AutomaticDriver,
}

/// Single-ticket dispatch state preventing duplicate driver dispatches of the same `yield`.
#[derive(Debug, Clone)]
enum PendingSlotState {
    None,
    /// Yielded by worker, waiting to be claimed once for dispatch (or answered via manual harness).
    ReadyToDispatch {
        ticket: PendingRequestTicket,
        side_effect: SideEffectClass,
        deadline: Instant,
    },
    /// Claimed once for driver dispatch (`claim_for_dispatch`); can NEVER be dispatched again.
    DispatchedOnce {
        ticket: PendingRequestTicket,
        #[allow(dead_code)]
        side_effect: SideEffectClass,
        deadline: Instant,
    },
}

enum ClaimOutcome {
    Claimed {
        ticket: PendingRequestTicket,
        deadline: Instant,
    },
    Finished(TurnOutcome),
}

/// Low-level controllable single-turn execution session bound to ONE dedicated Worker subprocess
/// and ONE live QuickJS Generator instance.
///
/// Intended for step-by-step protocol testing and custom host driver harnesses; production single-turn
/// execution should prefer `ProgramHost::run_turn`. Callers of `TurnSession` assume driver responsibility
/// to respond before each ticket's absolute `max_driver_wait_ms` deadline (invalid/duplicate submissions
/// never extend the deadline, and expired tickets terminate and reap immediately) and to report uncertain
/// writes via `report_uncertain_write_outcome`.
pub struct TurnSession {
    program: Arc<VerifiedProgram>,
    request_nonce: String,
    drive_mode: SessionDriveMode,
    limits: ScriptLimits,
    permissions: SharedPermissions,
    budget: TurnBudget,
    cancel: CancellationToken,
    worker: Option<WorkerSubprocess>,
    pending: PendingSlotState,
    finished: Option<TurnOutcome>,
    forbid_default_fallback: bool,
    telemetry: TurnTelemetry,
    turn_started_at: Instant,
}

impl TurnSession {
    pub fn start(
        executable: &WorkerExecutable,
        program: Arc<VerifiedProgram>,
        input: Value,
        limits: ScriptLimits,
        permissions: SharedPermissions,
        budget: TurnBudget,
        cancel: CancellationToken,
    ) -> Self {
        Self::start_with_mode(
            executable,
            program,
            input,
            limits,
            permissions,
            budget,
            cancel,
            SessionDriveMode::ManualHarness,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn start_with_mode(
        executable: &WorkerExecutable,
        program: Arc<VerifiedProgram>,
        input: Value,
        limits: ScriptLimits,
        permissions: SharedPermissions,
        budget: TurnBudget,
        cancel: CancellationToken,
        drive_mode: SessionDriveMode,
    ) -> Self {
        let seq = NEXT_EXECUTION_SEQ.fetch_add(1, Ordering::SeqCst);
        let execution_id = format!("turn_exec_{}_v{}", seq, program.version);
        let request_nonce = generate_nonce_hex();
        let turn_started_at = Instant::now();

        let telemetry = TurnTelemetry {
            execution_id: execution_id.clone(),
            program_version: program.version,
            ..TurnTelemetry::default()
        };

        let mut session = Self {
            program,
            request_nonce,
            drive_mode,
            limits,
            permissions,
            budget,
            cancel,
            worker: None,
            pending: PendingSlotState::None,
            finished: None,
            forbid_default_fallback: false,
            telemetry,
            turn_started_at,
        };

        session.bootstrap(executable, input);
        session
    }

    pub fn execution_id(&self) -> &str {
        &self.telemetry.execution_id
    }

    pub fn program_version(&self) -> u64 {
        self.program.version
    }

    pub fn worker_pid(&self) -> Option<u32> {
        self.telemetry.worker_pid
    }

    pub fn current_step(&self) -> SessionStep {
        if let Some(ref outcome) = self.finished {
            return SessionStep::Finished(outcome.clone());
        }
        match &self.pending {
            PendingSlotState::ReadyToDispatch { ticket, .. }
            | PendingSlotState::DispatchedOnce { ticket, .. } => {
                SessionStep::Pending(ticket.clone())
            }
            PendingSlotState::None => {
                unreachable!("active TurnSession must hold either finished outcome or pending slot")
            }
        }
    }

    /// Force-terminates the active turn and immediately kills & reaps (or hands off to `DeferredReaper`)
    /// the Worker subprocess.
    pub fn terminate_immediately(&mut self, reason: TerminationReason) -> TurnOutcome {
        if matches!(
            reason,
            TerminationReason::UncertainWriteOutcome { .. }
                | TerminationReason::InvalidDriverResponse { .. }
        ) {
            self.forbid_default_fallback = true;
        }
        self.pending = PendingSlotState::None;
        if let Some(mut w) = self.worker.take() {
            self.telemetry.worker_reap_status = Some(w.kill_and_reap());
        }
        if let Some(ref existing) = self.finished {
            return existing.clone();
        }
        self.telemetry.host_total_us = self.turn_started_at.elapsed().as_micros() as u64;
        let fallback_allowed =
            !self.forbid_default_fallback && self.telemetry.mutating_dispatches == 0;
        let outcome = TurnOutcome::Terminated {
            reason,
            fallback_to_default_allowed: fallback_allowed,
            telemetry: self.telemetry.clone(),
        };
        self.finished = Some(outcome.clone());
        outcome
    }

    /// Atomically transitions the single pending ticket from `ReadyToDispatch` -> `DispatchedOnce`,
    /// enforcing the ticket's absolute deadline and evaluating live permissions + side-effect
    /// classification on the exact same lock snapshot.
    ///
    /// A ticket that has already been claimed (`DispatchedOnce`) can NEVER be claimed a second time.
    fn claim_for_dispatch(&mut self) -> ClaimOutcome {
        if let Some(ref outcome) = self.finished {
            return ClaimOutcome::Finished(outcome.clone());
        }
        if self.cancel.is_cancelled() {
            return ClaimOutcome::Finished(
                self.terminate_immediately(TerminationReason::Cancelled),
            );
        }

        let prev = std::mem::replace(&mut self.pending, PendingSlotState::None);
        match prev {
            PendingSlotState::ReadyToDispatch {
                ticket,
                side_effect: initial_side_effect,
                deadline,
            } => {
                if Instant::now() >= deadline {
                    return ClaimOutcome::Finished(self.terminate_immediately(
                        TerminationReason::DriverWaitTimeout {
                            step_seq: ticket.step_seq,
                            timeout_ms: self.limits.max_driver_wait_ms,
                        },
                    ));
                }

                let auth_class = self
                    .permissions
                    .read()
                    .expect("permission policy lock poisoned")
                    .authorize_and_classify(&ticket.request);

                match auth_class {
                    Err(target) => ClaimOutcome::Finished(self.terminate_immediately(
                        TerminationReason::PermissionDenied {
                            step_seq: ticket.step_seq,
                            target,
                        },
                    )),
                    Ok(live_side_effect) => {
                        let side_effect = if initial_side_effect == SideEffectClass::Mutating
                            || live_side_effect == SideEffectClass::Mutating
                        {
                            SideEffectClass::Mutating
                        } else {
                            SideEffectClass::ReadOnly
                        };
                        if side_effect == SideEffectClass::Mutating {
                            self.telemetry.mutating_dispatches =
                                self.telemetry.mutating_dispatches.saturating_add(1);
                            self.forbid_default_fallback = true;
                        }
                        self.pending = PendingSlotState::DispatchedOnce {
                            ticket: ticket.clone(),
                            side_effect,
                            deadline,
                        };
                        ClaimOutcome::Claimed { ticket, deadline }
                    }
                }
            }
            PendingSlotState::DispatchedOnce { ticket, .. } => {
                // Defensive invariant: a ticket already dispatched once must never re-dispatch.
                self.forbid_default_fallback = true;
                ClaimOutcome::Finished(self.terminate_immediately(
                    TerminationReason::ScriptFailure {
                        phase: DiagnosticPhase::TurnStep,
                        kind: WorkerFailureKind::ProtocolViolation,
                        code: ScriptDiagnosticCode::EnvelopeMismatch,
                    },
                ))
                .with_consumed_step(ticket.step_seq)
            }
            PendingSlotState::None => ClaimOutcome::Finished(self.terminate_immediately(
                TerminationReason::ScriptFailure {
                    phase: DiagnosticPhase::TurnStep,
                    kind: WorkerFailureKind::ProtocolViolation,
                    code: ScriptDiagnosticCode::EnvelopeMismatch,
                },
            )),
        }
    }

    fn active_turn_phase(&self) -> DiagnosticPhase {
        if self.telemetry.yield_count == 0 {
            DiagnosticPhase::TurnBootstrap
        } else {
            DiagnosticPhase::TurnStep
        }
    }

    /// Delivers the outcome of an already-dispatched driver call (`run_turn`).
    ///
    /// Precedence order:
    /// 1. `UncertainWriteOutcome` is NEVER masked by concurrent timeout, cancellation, or
    ///    permission revocation — it is always reported explicitly with `fallback_to_default_allowed = false`
    ///    and never reinjected.
    /// 2. Unified absolute `deadline` re-check before accepting any `Resolve` or `RecoverableError`.
    /// 3. Cancellation and live permission re-verification before reinjecting into QuickJS.
    /// 4. Payload size/depth bounds check (`InvalidDriverResponse` forbids fallback).
    fn complete_dispatched_step(&mut self, outcome: DriverDispatchOutcome) -> SessionStep {
        let prev = std::mem::replace(&mut self.pending, PendingSlotState::None);
        let PendingSlotState::DispatchedOnce {
            ticket, deadline, ..
        } = prev
        else {
            let out = self.terminate_immediately(TerminationReason::ScriptFailure {
                phase: DiagnosticPhase::TurnStep,
                kind: WorkerFailureKind::ProtocolViolation,
                code: ScriptDiagnosticCode::EnvelopeMismatch,
            });
            return SessionStep::Finished(out);
        };

        // 1. Known write uncertainty takes highest precedence over timeout, cancel, or revocation!
        if matches!(outcome, DriverDispatchOutcome::UncertainWriteOutcome { .. }) {
            self.forbid_default_fallback = true;
            let out = self.terminate_immediately(TerminationReason::UncertainWriteOutcome {
                step_seq: ticket.step_seq,
            });
            return SessionStep::Finished(out);
        }

        // 2. Re-check unified absolute driver deadline BEFORE accepting the returned outcome.
        if Instant::now() >= deadline {
            let out = self.terminate_immediately(TerminationReason::DriverWaitTimeout {
                step_seq: ticket.step_seq,
                timeout_ms: self.limits.max_driver_wait_ms,
            });
            return SessionStep::Finished(out);
        }

        // 3. Re-check cancellation and live permission BEFORE reinjecting/settling.
        if self.cancel.is_cancelled() {
            let out = self.terminate_immediately(TerminationReason::Cancelled);
            return SessionStep::Finished(out);
        }

        let post_wait_auth = self
            .permissions
            .read()
            .expect("permission policy lock poisoned")
            .authorize(&ticket.request);
        if let Err(target) = post_wait_auth {
            let out = self.terminate_immediately(TerminationReason::PermissionDenied {
                step_seq: ticket.step_seq,
                target,
            });
            return SessionStep::Finished(out);
        }

        let outbound_frame = match outcome {
            DriverDispatchOutcome::UncertainWriteOutcome { .. } => unreachable!(),
            DriverDispatchOutcome::Resolve(val) => {
                if let Err(proto_err) = validate_value_bounds(&val, &self.limits) {
                    self.forbid_default_fallback = true;
                    let out =
                        self.terminate_immediately(TerminationReason::InvalidDriverResponse {
                            step_seq: ticket.step_seq,
                            error: proto_err,
                        });
                    return SessionStep::Finished(out);
                }
                HostToWorkerFrame::ResumeValue {
                    execution_id: ticket.execution_id,
                    step_seq: ticket.step_seq,
                    request_id: ticket.request_id,
                    value: val,
                }
            }
            DriverDispatchOutcome::RecoverableError(err) => {
                let err_check = err.validate(&self.limits).and_then(|()| {
                    let v =
                        serde_json::to_value(&err).map_err(|e| ProtocolError::MalformedJson {
                            line: e.line(),
                            column: e.column(),
                        })?;
                    validate_value_bounds(&v, &self.limits).map(|_| ())
                });
                if let Err(proto_err) = err_check {
                    self.forbid_default_fallback = true;
                    let out =
                        self.terminate_immediately(TerminationReason::InvalidDriverResponse {
                            step_seq: ticket.step_seq,
                            error: proto_err,
                        });
                    return SessionStep::Finished(out);
                }
                HostToWorkerFrame::ResumeThrow {
                    execution_id: ticket.execution_id,
                    step_seq: ticket.step_seq,
                    request_id: ticket.request_id,
                    error: err,
                }
            }
        };

        self.send_and_advance(outbound_frame)
    }

    /// Explicitly reports an uncertain external write outcome on a manual `TurnSession`.
    ///
    /// Takes precedence over concurrent expiry, cancellation, or permission revocation,
    /// immediately terminates & reaps without reinjection, and forbids default fallback.
    pub fn report_uncertain_write_outcome(
        &mut self,
        execution_id: &str,
        step_seq: u32,
        request_id: &str,
    ) -> Result<TurnOutcome, ResponseRejectError> {
        if self.finished.is_some() {
            return Err(ResponseRejectError::SessionNotPending);
        }
        let expected = match &self.pending {
            PendingSlotState::ReadyToDispatch { ticket, .. }
            | PendingSlotState::DispatchedOnce { ticket, .. } => ticket,
            PendingSlotState::None => return Err(ResponseRejectError::SessionNotPending),
        };
        if execution_id != expected.execution_id {
            return Err(ResponseRejectError::ExecutionMismatch);
        }
        if step_seq != expected.step_seq || request_id != expected.request_id {
            return Err(ResponseRejectError::StepOrIdMismatch {
                expected_step: expected.step_seq,
                actual_step: step_seq,
            });
        }
        self.forbid_default_fallback = true;
        Ok(self.terminate_immediately(TerminationReason::UncertainWriteOutcome { step_seq }))
    }

    /// Manual step-by-step response submission API for test harnesses and custom drivers.
    ///
    /// - Enforces the pending ticket's fixed absolute `max_driver_wait_ms` deadline BEFORE
    ///   envelope/bounds checks (so bad/duplicate submissions never extend or reset the timer);
    ///   expired submissions terminate and reap the session as `DriverWaitTimeout` and return
    ///   `Err(ResponseRejectError::TicketExpired)`.
    /// - Non-expired out-of-order, duplicate, cross-execution, or oversized responses return
    ///   `Err(ResponseRejectError)` WITHOUT consuming the pending ticket or advancing QuickJS.
    /// - Uses the immutable `SideEffectClass` captured when the ticket was issued (never
    ///   re-classifying after permission mutations).
    pub fn submit_response(
        &mut self,
        response: SessionResponse,
    ) -> Result<SessionStep, ResponseRejectError> {
        if self.finished.is_some() {
            return Err(ResponseRejectError::SessionNotPending);
        }

        let (
            expected_exec,
            expected_step,
            expected_req_id,
            expected_req,
            frozen_side_effect,
            deadline,
            was_ready,
        ) = match &self.pending {
            PendingSlotState::ReadyToDispatch {
                ticket,
                side_effect,
                deadline,
            } => (
                ticket.execution_id.clone(),
                ticket.step_seq,
                ticket.request_id.clone(),
                ticket.request.clone(),
                *side_effect,
                *deadline,
                true,
            ),
            PendingSlotState::DispatchedOnce {
                ticket,
                side_effect,
                deadline,
            } => (
                ticket.execution_id.clone(),
                ticket.step_seq,
                ticket.request_id.clone(),
                ticket.request.clone(),
                *side_effect,
                *deadline,
                false,
            ),
            PendingSlotState::None => return Err(ResponseRejectError::SessionNotPending),
        };

        // 1. Check fixed absolute ticket deadline FIRST so malformed/duplicate calls cannot reset or bypass expiry.
        if Instant::now() >= deadline {
            let timeout_ms = self.limits.max_driver_wait_ms;
            self.terminate_immediately(TerminationReason::DriverWaitTimeout {
                step_seq: expected_step,
                timeout_ms,
            });
            return Err(ResponseRejectError::TicketExpired {
                step_seq: expected_step,
                timeout_ms,
            });
        }

        // 2. Check cancellation and live authorization (without retroactively re-classifying side effects).
        if self.cancel.is_cancelled() {
            let out = self.terminate_immediately(TerminationReason::Cancelled);
            return Ok(SessionStep::Finished(out));
        }

        let live_auth = self
            .permissions
            .read()
            .expect("permission policy lock poisoned")
            .authorize(&expected_req);
        if let Err(target) = live_auth {
            let out = self.terminate_immediately(TerminationReason::PermissionDenied {
                step_seq: expected_step,
                target,
            });
            return Ok(SessionStep::Finished(out));
        }

        // 3. Validate response envelope and payload bounds without consuming the ticket on failure.
        if response.execution_id != expected_exec {
            return Err(ResponseRejectError::ExecutionMismatch);
        }

        if response.step_seq != expected_step || response.request_id != expected_req_id {
            return Err(ResponseRejectError::StepOrIdMismatch {
                expected_step,
                actual_step: response.step_seq,
            });
        }

        let outbound_frame = match response.payload {
            SessionResponsePayload::Value(val) => {
                validate_value_bounds(&val, &self.limits)
                    .map_err(ResponseRejectError::InvalidPayloadBounds)?;
                HostToWorkerFrame::ResumeValue {
                    execution_id: response.execution_id,
                    step_seq: response.step_seq,
                    request_id: response.request_id,
                    value: val,
                }
            }
            SessionResponsePayload::RecoverableError(err) => {
                err.validate(&self.limits)
                    .map_err(ResponseRejectError::InvalidPayloadBounds)?;
                let err_val = serde_json::to_value(&err)
                    .map_err(|e| ProtocolError::MalformedJson {
                        line: e.line(),
                        column: e.column(),
                    })
                    .map_err(ResponseRejectError::InvalidPayloadBounds)?;
                validate_value_bounds(&err_val, &self.limits)
                    .map_err(ResponseRejectError::InvalidPayloadBounds)?;
                HostToWorkerFrame::ResumeThrow {
                    execution_id: response.execution_id,
                    step_seq: response.step_seq,
                    request_id: response.request_id,
                    error: err,
                }
            }
        };

        // 4. Re-check absolute ticket deadline right before accepting and sending the resume frame.
        if Instant::now() >= deadline {
            let timeout_ms = self.limits.max_driver_wait_ms;
            self.terminate_immediately(TerminationReason::DriverWaitTimeout {
                step_seq: expected_step,
                timeout_ms,
            });
            return Err(ResponseRejectError::TicketExpired {
                step_seq: expected_step,
                timeout_ms,
            });
        }

        if was_ready && frozen_side_effect == SideEffectClass::Mutating {
            self.telemetry.mutating_dispatches =
                self.telemetry.mutating_dispatches.saturating_add(1);
            self.forbid_default_fallback = true;
        }
        self.pending = PendingSlotState::None;

        Ok(self.send_and_advance(outbound_frame))
    }

    fn send_and_advance(&mut self, outbound_frame: HostToWorkerFrame) -> SessionStep {
        // Share ONE absolute IPC watchdog deadline across both send and recv (never resetting!).
        let ipc_timeout = self.limits.host_step_watchdog_timeout();
        let ipc_timeout_ms = ipc_timeout.as_millis() as u64;
        let ipc_deadline = Instant::now() + ipc_timeout;
        let cancel = self.cancel.clone();

        let send_res = self
            .worker
            .as_mut()
            .expect("active session must hold worker")
            .send_frame_until_deadline(&outbound_frame, ipc_deadline, ipc_timeout_ms, &cancel);

        match send_res {
            Ok(()) => {}
            Err(WorkerTransportError::Cancelled) => {
                let out = self.terminate_immediately(TerminationReason::Cancelled);
                return SessionStep::Finished(out);
            }
            Err(transport_err) => {
                let out =
                    self.terminate_immediately(TerminationReason::WorkerTransport(transport_err));
                return SessionStep::Finished(out);
            }
        }

        let recv_res = self
            .worker
            .as_mut()
            .expect("active session must hold worker")
            .recv_frame_until_deadline(ipc_deadline, ipc_timeout_ms, &cancel);

        match recv_res {
            Ok(frame) => {
                if Instant::now() >= ipc_deadline {
                    let out = self.terminate_immediately(TerminationReason::WorkerTransport(
                        WorkerTransportError::StepWatchdogTimeout {
                            timeout_ms: ipc_timeout_ms,
                        },
                    ));
                    return SessionStep::Finished(out);
                }
                self.ingest_worker_frame(frame);
                self.current_step()
            }
            Err(WorkerTransportError::Cancelled) => {
                let out = self.terminate_immediately(TerminationReason::Cancelled);
                SessionStep::Finished(out)
            }
            Err(err) => {
                let out = self.terminate_immediately(TerminationReason::WorkerTransport(err));
                SessionStep::Finished(out)
            }
        }
    }

    fn bootstrap(&mut self, executable: &WorkerExecutable, input: Value) {
        if self.cancel.is_cancelled() {
            self.terminate_immediately(TerminationReason::Cancelled);
            return;
        }

        if let Err(err) = validate_value_bounds(&input, &self.limits) {
            self.terminate_immediately(TerminationReason::InvalidInput(err));
            return;
        }

        // Share ONE absolute IPC watchdog deadline across bootstrap send + initial worker step + recv!
        let ipc_timeout = self.limits.host_step_watchdog_timeout();
        let ipc_timeout_ms = ipc_timeout.as_millis() as u64;
        let ipc_deadline = Instant::now() + ipc_timeout;

        let mut worker = match WorkerSubprocess::spawn(executable, &self.limits) {
            Ok(w) => w,
            Err(err) => {
                self.terminate_immediately(TerminationReason::WorkerTransport(err));
                return;
            }
        };
        self.telemetry.worker_pid = Some(worker.pid());

        let start_frame = HostToWorkerFrame::StartTurn {
            execution_id: self.telemetry.execution_id.clone(),
            request_nonce: self.request_nonce.clone(),
            source: self.program.source.to_string(),
            input,
            limits: self.limits.clone(),
        };

        if let Err(err) = worker.send_frame_until_deadline(
            &start_frame,
            ipc_deadline,
            ipc_timeout_ms,
            &self.cancel,
        ) {
            self.telemetry.worker_reap_status = Some(worker.kill_and_reap());
            match err {
                WorkerTransportError::Cancelled => {
                    self.terminate_immediately(TerminationReason::Cancelled);
                }
                other => {
                    self.terminate_immediately(TerminationReason::WorkerTransport(other));
                }
            }
            return;
        }

        let frame_res =
            worker.recv_frame_until_deadline(ipc_deadline, ipc_timeout_ms, &self.cancel);
        self.worker = Some(worker);

        match frame_res {
            Ok(frame) => {
                if Instant::now() >= ipc_deadline {
                    self.terminate_immediately(TerminationReason::WorkerTransport(
                        WorkerTransportError::StepWatchdogTimeout {
                            timeout_ms: ipc_timeout_ms,
                        },
                    ));
                    return;
                }
                self.ingest_worker_frame(frame);
            }
            Err(WorkerTransportError::Cancelled) => {
                self.terminate_immediately(TerminationReason::Cancelled);
            }
            Err(err) => {
                self.terminate_immediately(TerminationReason::WorkerTransport(err));
            }
        }
    }

    fn ingest_worker_frame(&mut self, frame: WorkerToHostFrame) {
        if let Some(pid) = self.telemetry.worker_pid {
            let sample = sample_proc_memory(pid);
            if sample.vm_rss_kib.is_some() {
                self.telemetry.proc_memory = sample;
            }
        }

        match frame {
            WorkerToHostFrame::Yielded {
                execution_id,
                step_seq,
                request_id,
                request,
                quickjs_init_us,
                cumulative_js_us,
                quickjs_heap_bytes,
                ..
            } => {
                self.telemetry.quickjs_init_us = quickjs_init_us;
                self.telemetry.cumulative_js_us = cumulative_js_us;
                self.telemetry.peak_quickjs_heap_bytes = self
                    .telemetry
                    .peak_quickjs_heap_bytes
                    .max(quickjs_heap_bytes);

                let expected_seq = self.telemetry.yield_count;
                let expected_req_id = expected_step_request_id(
                    &self.telemetry.execution_id,
                    &self.request_nonce,
                    expected_seq,
                );

                // Parent authoritatively verifies execution_id, step_seq, AND nonce-bound request_id!
                if execution_id != self.telemetry.execution_id
                    || step_seq != expected_seq
                    || request_id != expected_req_id
                {
                    let phase = self.active_turn_phase();
                    self.terminate_immediately(TerminationReason::ScriptFailure {
                        phase,
                        kind: WorkerFailureKind::ProtocolViolation,
                        code: ScriptDiagnosticCode::EnvelopeMismatch,
                    });
                    return;
                }

                if request.validate(&self.limits).is_err() {
                    let phase = self.active_turn_phase();
                    self.terminate_immediately(TerminationReason::ScriptFailure {
                        phase,
                        kind: WorkerFailureKind::InvalidRequest,
                        code: ScriptDiagnosticCode::InvalidYieldRequest,
                    });
                    return;
                }

                let next_yield_count = self.telemetry.yield_count.saturating_add(1);
                if next_yield_count > self.limits.max_yield_requests {
                    self.terminate_immediately(TerminationReason::YieldLimitExceeded {
                        step_seq,
                        max_yields: self.limits.max_yield_requests,
                    });
                    return;
                }

                let auth_class = self
                    .permissions
                    .read()
                    .expect("permission policy lock poisoned")
                    .authorize_and_classify(&request);
                let side_effect = match auth_class {
                    Ok(se) => se,
                    Err(target) => {
                        self.terminate_immediately(TerminationReason::PermissionDenied {
                            step_seq,
                            target,
                        });
                        return;
                    }
                };

                if let Err(limit_kind) = self
                    .budget
                    .try_consume(&mut self.telemetry.budget_used, &request)
                {
                    self.terminate_immediately(TerminationReason::BudgetExhausted {
                        step_seq,
                        limit_kind,
                    });
                    return;
                }

                // When handing a mutating ticket across the manual harness boundary, conservatively
                // latch `forbid_default_fallback = true` immediately (without inflating actual
                // `mutating_dispatches`) so subsequent revocation/timeout/cancellation cannot
                // allow blind default fallback after an external caller received a write ticket.
                if self.drive_mode == SessionDriveMode::ManualHarness
                    && side_effect == SideEffectClass::Mutating
                {
                    self.forbid_default_fallback = true;
                }

                let deadline = Instant::now() + self.limits.driver_wait_timeout();
                self.telemetry.yield_count = next_yield_count;
                self.pending = PendingSlotState::ReadyToDispatch {
                    ticket: PendingRequestTicket {
                        execution_id,
                        step_seq,
                        request_id,
                        request,
                    },
                    side_effect,
                    deadline,
                };
            }
            WorkerToHostFrame::Completed {
                execution_id,
                total_yields,
                value,
                quickjs_init_us,
                cumulative_js_us,
                quickjs_heap_bytes,
                ..
            } => {
                self.telemetry.quickjs_init_us = quickjs_init_us;
                self.telemetry.cumulative_js_us = cumulative_js_us;
                self.telemetry.peak_quickjs_heap_bytes = self
                    .telemetry
                    .peak_quickjs_heap_bytes
                    .max(quickjs_heap_bytes);

                if self.cancel.is_cancelled() {
                    self.terminate_immediately(TerminationReason::Cancelled);
                    return;
                }

                if execution_id != self.telemetry.execution_id
                    || total_yields != self.telemetry.yield_count
                {
                    self.terminate_immediately(TerminationReason::ScriptFailure {
                        phase: DiagnosticPhase::TurnCompletion,
                        kind: WorkerFailureKind::ProtocolViolation,
                        code: ScriptDiagnosticCode::EnvelopeMismatch,
                    });
                    return;
                }

                if validate_value_bounds(&value, &self.limits).is_err() {
                    self.terminate_immediately(TerminationReason::ScriptFailure {
                        phase: DiagnosticPhase::TurnCompletion,
                        kind: WorkerFailureKind::PayloadLimitExceeded,
                        code: ScriptDiagnosticCode::PayloadBoundsExceeded,
                    });
                    return;
                }

                if let Some(mut w) = self.worker.take() {
                    self.telemetry.worker_reap_status = Some(w.graceful_shutdown_or_kill());
                }

                self.telemetry.host_total_us = self.turn_started_at.elapsed().as_micros() as u64;
                self.finished = Some(TurnOutcome::Completed {
                    candidate_value: value,
                    telemetry: self.telemetry.clone(),
                });
            }
            WorkerToHostFrame::Failed {
                kind,
                code,
                cumulative_js_us,
                ..
            } => {
                self.telemetry.cumulative_js_us = cumulative_js_us;
                let phase = self.active_turn_phase();
                self.terminate_immediately(TerminationReason::ScriptFailure { phase, kind, code });
            }
            WorkerToHostFrame::CandidateValid { .. }
            | WorkerToHostFrame::CandidateInvalid { .. } => {
                let phase = self.active_turn_phase();
                self.terminate_immediately(TerminationReason::ScriptFailure {
                    phase,
                    kind: WorkerFailureKind::ProtocolViolation,
                    code: ScriptDiagnosticCode::UnexpectedFrameInActiveTurn,
                });
            }
        }
    }
}

impl ClaimOutcome {
    fn with_consumed_step(self, _step_seq: u32) -> Self {
        self
    }
}

/// In-memory Agent Program host managing isolated candidate validation, atomic version swaps,
/// and single-turn resident Worker execution.
pub struct ProgramHost {
    executable: WorkerExecutable,
    limits: ScriptLimits,
    next_version: AtomicU64,
    active_program: RwLock<Option<Arc<VerifiedProgram>>>,
}

impl ProgramHost {
    pub fn new(executable: WorkerExecutable, limits: ScriptLimits) -> Self {
        Self {
            executable,
            limits,
            next_version: AtomicU64::new(1),
            active_program: RwLock::new(None),
        }
    }

    pub fn with_default_worker(limits: ScriptLimits) -> Result<Self, std::io::ErrorKind> {
        let exe = WorkerExecutable::detect_default()?;
        Ok(Self::new(exe, limits))
    }

    pub fn executable(&self) -> &WorkerExecutable {
        &self.executable
    }

    pub fn limits(&self) -> &ScriptLimits {
        &self.limits
    }

    pub fn active_program(&self) -> Option<Arc<VerifiedProgram>> {
        self.active_program
            .read()
            .expect("active_program lock poisoned")
            .clone()
    }

    /// Validates a candidate ES module Program inside a dedicated isolated Worker subprocess
    /// without dispatching any business requests.
    pub fn publish_candidate(
        &self,
        source: impl Into<String>,
    ) -> Result<Arc<VerifiedProgram>, CandidateRejectError> {
        let source = source.into();
        if source.len() > self.limits.max_program_bytes {
            return Err(CandidateRejectError::SourceTooLarge {
                actual: source.len(),
                max: self.limits.max_program_bytes,
            });
        }

        let cancel = CancellationToken::new();
        // Share ONE absolute IPC watchdog deadline across candidate send + worker validation + recv!
        let ipc_timeout = self.limits.host_step_watchdog_timeout();
        let ipc_timeout_ms = ipc_timeout.as_millis() as u64;
        let ipc_deadline = Instant::now() + ipc_timeout;

        let mut worker = WorkerSubprocess::spawn(&self.executable, &self.limits)
            .map_err(CandidateRejectError::WorkerFailure)?;

        let req_id = format!(
            "cand_{}_{}",
            NEXT_EXECUTION_SEQ.fetch_add(1, Ordering::SeqCst),
            generate_nonce_hex()
        );
        let frame = HostToWorkerFrame::ValidateCandidate {
            request_id: req_id.clone(),
            source: source.clone(),
            limits: self.limits.clone(),
        };

        worker
            .send_frame_until_deadline(&frame, ipc_deadline, ipc_timeout_ms, &cancel)
            .map_err(CandidateRejectError::WorkerFailure)?;

        let reply = worker
            .recv_frame_until_deadline(ipc_deadline, ipc_timeout_ms, &cancel)
            .map_err(CandidateRejectError::WorkerFailure)?;
        let _ = worker.graceful_shutdown_or_kill();

        if Instant::now() >= ipc_deadline {
            return Err(CandidateRejectError::WorkerFailure(
                WorkerTransportError::StepWatchdogTimeout {
                    timeout_ms: ipc_timeout_ms,
                },
            ));
        }

        match reply {
            WorkerToHostFrame::CandidateValid {
                request_id,
                quickjs_init_us,
                validate_js_us,
                ..
            } if request_id == req_id => {
                let version = self.next_version.fetch_add(1, Ordering::SeqCst);
                let verified = Arc::new(VerifiedProgram {
                    version,
                    source_sha256: sha256_hex(source.as_bytes()),
                    source: Arc::from(source),
                    validate_quickjs_init_us: quickjs_init_us,
                    validate_js_us,
                });
                let mut guard = self
                    .active_program
                    .write()
                    .expect("active_program lock poisoned");
                *guard = Some(Arc::clone(&verified));
                Ok(verified)
            }
            WorkerToHostFrame::CandidateInvalid {
                request_id,
                kind,
                code,
            } if request_id == req_id => Err(CandidateRejectError::InvalidProgram {
                phase: DiagnosticPhase::CandidateValidation,
                kind,
                code,
            }),
            WorkerToHostFrame::CandidateValid { .. }
            | WorkerToHostFrame::CandidateInvalid { .. } => {
                Err(CandidateRejectError::InvalidProgram {
                    phase: DiagnosticPhase::CandidateValidation,
                    kind: WorkerFailureKind::ProtocolViolation,
                    code: ScriptDiagnosticCode::EnvelopeMismatch,
                })
            }
            WorkerToHostFrame::Yielded { .. }
            | WorkerToHostFrame::Completed { .. }
            | WorkerToHostFrame::Failed { .. } => Err(CandidateRejectError::InvalidProgram {
                phase: DiagnosticPhase::CandidateValidation,
                kind: WorkerFailureKind::ProtocolViolation,
                code: ScriptDiagnosticCode::UnexpectedFrameInCandidateValidation,
            }),
        }
    }

    /// Starts a low-level step-by-step `TurnSession` harness pinned to the currently active Program version.
    ///
    /// Intended for step-by-step protocol testing and custom external drivers; callers must submit
    /// each step response within `max_driver_wait_ms` (expired tickets terminate and reap immediately).
    pub fn start_session(
        &self,
        input: Value,
        permissions: SharedPermissions,
        budget: TurnBudget,
        cancel: CancellationToken,
    ) -> Result<TurnSession, &'static str> {
        let prog = self
            .active_program()
            .ok_or("no active VerifiedProgram published on ProgramHost")?;
        Ok(TurnSession::start_with_mode(
            &self.executable,
            prog,
            input,
            self.limits.clone(),
            permissions,
            budget,
            cancel,
            SessionDriveMode::ManualHarness,
        ))
    }

    /// Executes a complete single turn end-to-end against `driver`, owning unified absolute wait
    /// deadlines (verified before every poll and before accepting any result), mid-wait cancellation
    /// and live permission revocation, single-dispatch ticket enforcement, and highest-precedence
    /// `UncertainWriteOutcome` / post-write non-fallback termination.
    pub fn run_turn<D: TurnDriver>(
        &self,
        input: Value,
        permissions: SharedPermissions,
        budget: TurnBudget,
        cancel: CancellationToken,
        driver: &mut D,
    ) -> Result<TurnOutcome, &'static str> {
        let prog = self
            .active_program()
            .ok_or("no active VerifiedProgram published on ProgramHost")?;
        let mut session = TurnSession::start_with_mode(
            &self.executable,
            prog,
            input,
            self.limits.clone(),
            Arc::clone(&permissions),
            budget,
            cancel.clone(),
            SessionDriveMode::AutomaticDriver,
        );

        loop {
            let (ticket, deadline) = match session.claim_for_dispatch() {
                ClaimOutcome::Finished(outcome) => return Ok(outcome),
                ClaimOutcome::Claimed { ticket, deadline } => (ticket, deadline),
            };

            if Instant::now() >= deadline {
                return Ok(
                    session.terminate_immediately(TerminationReason::DriverWaitTimeout {
                        step_seq: ticket.step_seq,
                        timeout_ms: self.limits.max_driver_wait_ms,
                    }),
                );
            }

            let submit_at = Instant::now();
            let dispatch_out =
                match driver.submit(&ticket.execution_id, ticket.step_seq, &ticket.request) {
                    DriverSubmission::Ready(out) => out,
                    DriverSubmission::Pending(mut pending_call) => {
                        loop {
                            if cancel.is_cancelled() {
                                pending_call.abort();
                                return Ok(
                                    session.terminate_immediately(TerminationReason::Cancelled)
                                );
                            }

                            let live_auth = permissions
                                .read()
                                .expect("permission policy lock poisoned")
                                .authorize(&ticket.request);
                            if let Err(target) = live_auth {
                                pending_call.abort();
                                return Ok(session.terminate_immediately(
                                    TerminationReason::PermissionDenied {
                                        step_seq: ticket.step_seq,
                                        target,
                                    },
                                ));
                            }

                            // Verify unified absolute deadline BEFORE polling `pending_call`.
                            let now_before_poll = Instant::now();
                            if now_before_poll >= deadline {
                                pending_call.abort();
                                return Ok(session.terminate_immediately(
                                    TerminationReason::DriverWaitTimeout {
                                        step_seq: ticket.step_seq,
                                        timeout_ms: self.limits.max_driver_wait_ms,
                                    },
                                ));
                            }

                            // Because `now_before_poll < deadline` and `submit_at >= ticket_issued_at`,
                            // `elapsed_for_poll` is strictly `< max_driver_wait_ms`.
                            let elapsed_for_poll =
                                now_before_poll.saturating_duration_since(submit_at);
                            if let Some(ready_out) = pending_call.poll(elapsed_for_poll) {
                                break ready_out;
                            }

                            let now_after_poll = Instant::now();
                            if now_after_poll >= deadline {
                                pending_call.abort();
                                return Ok(session.terminate_immediately(
                                    TerminationReason::DriverWaitTimeout {
                                        step_seq: ticket.step_seq,
                                        timeout_ms: self.limits.max_driver_wait_ms,
                                    },
                                ));
                            }

                            let remaining = deadline.saturating_duration_since(now_after_poll);
                            thread::sleep(remaining.min(Duration::from_micros(500)));
                        }
                    }
                };

            if let SessionStep::Finished(outcome) = session.complete_dispatched_step(dispatch_out) {
                return Ok(outcome);
            }
        }
    }
}

#[cfg(test)]
mod tests;
