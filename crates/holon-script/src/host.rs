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
    sample_proc_memory, CancellationToken, ProcMemorySample, WorkerExecutable, WorkerSubprocess,
    WorkerTransportError,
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

/// Rejection error for manual `TurnSession::submit_response` when a duplicate, stale,
/// cross-execution, out-of-order, or oversized response is presented (does NOT advance Generator).
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum ResponseRejectError {
    #[error("execution is already finished or terminated; late response ignored")]
    SessionNotPending,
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

/// Single-ticket dispatch state preventing duplicate driver dispatches of the same `yield`.
#[derive(Debug, Clone)]
enum PendingSlotState {
    None,
    /// Yielded by worker, waiting to be claimed once for dispatch.
    ReadyToDispatch(PendingRequestTicket),
    /// Claimed once for driver dispatch (`claim_for_dispatch`); can NEVER be dispatched again.
    DispatchedOnce {
        ticket: PendingRequestTicket,
        #[allow(dead_code)]
        side_effect: SideEffectClass,
    },
}

enum ClaimOutcome {
    Claimed(PendingRequestTicket),
    Finished(TurnOutcome),
}

/// Controllable single-turn execution session bound to ONE dedicated Worker subprocess
/// and ONE live QuickJS Generator instance.
pub struct TurnSession {
    program: Arc<VerifiedProgram>,
    request_nonce: String,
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
            PendingSlotState::ReadyToDispatch(ticket)
            | PendingSlotState::DispatchedOnce { ticket, .. } => {
                SessionStep::Pending(ticket.clone())
            }
            PendingSlotState::None => {
                unreachable!("active TurnSession must hold either finished outcome or pending slot")
            }
        }
    }

    /// Force-terminates the active turn and immediately kills & reaps the Worker subprocess.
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
            w.kill_and_reap();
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
    /// evaluating live permissions and side-effect classification on the exact same lock snapshot.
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
            PendingSlotState::ReadyToDispatch(ticket) => {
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
                    Ok(side_effect) => {
                        if side_effect == SideEffectClass::Mutating {
                            self.telemetry.mutating_dispatches =
                                self.telemetry.mutating_dispatches.saturating_add(1);
                            self.forbid_default_fallback = true;
                        }
                        self.pending = PendingSlotState::DispatchedOnce {
                            ticket: ticket.clone(),
                            side_effect,
                        };
                        ClaimOutcome::Claimed(ticket)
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
    /// Re-verifies cancellation and live permission BEFORE reinjecting into QuickJS, and treats
    /// any oversized/over-depth driver response (including `RecoverableError`) as terminal
    /// with `fallback_to_default_allowed = false`.
    fn complete_dispatched_step(&mut self, outcome: DriverDispatchOutcome) -> SessionStep {
        if self.cancel.is_cancelled() {
            let out = self.terminate_immediately(TerminationReason::Cancelled);
            return SessionStep::Finished(out);
        }

        let prev = std::mem::replace(&mut self.pending, PendingSlotState::None);
        let PendingSlotState::DispatchedOnce { ticket, .. } = prev else {
            let out = self.terminate_immediately(TerminationReason::ScriptFailure {
                phase: DiagnosticPhase::TurnStep,
                kind: WorkerFailureKind::ProtocolViolation,
                code: ScriptDiagnosticCode::EnvelopeMismatch,
            });
            return SessionStep::Finished(out);
        };

        // Re-check live permission right before reinjection/settlement: if revoked while waiting
        // (e.g., via side_hook before return), do NOT reinject or allow `return yield` to complete!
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
            DriverDispatchOutcome::UncertainWriteOutcome { .. } => {
                self.forbid_default_fallback = true;
                let out = self.terminate_immediately(TerminationReason::UncertainWriteOutcome {
                    step_seq: ticket.step_seq,
                });
                return SessionStep::Finished(out);
            }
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

    /// Manual step-by-step response submission API.
    ///
    /// Out-of-order, duplicate, stale, cross-execution, late, or over-bound responses return
    /// `Err(ResponseRejectError)` WITHOUT consuming the pending ticket or advancing the Generator.
    /// Cancellation or permission revocation while pending terminates and reaps immediately.
    pub fn submit_response(
        &mut self,
        response: SessionResponse,
    ) -> Result<SessionStep, ResponseRejectError> {
        if self.finished.is_some() {
            return Err(ResponseRejectError::SessionNotPending);
        }

        if self.cancel.is_cancelled() {
            let out = self.terminate_immediately(TerminationReason::Cancelled);
            return Ok(SessionStep::Finished(out));
        }

        let expected = match &self.pending {
            PendingSlotState::ReadyToDispatch(t)
            | PendingSlotState::DispatchedOnce { ticket: t, .. } => t,
            PendingSlotState::None => return Err(ResponseRejectError::SessionNotPending),
        };

        // Re-verify live authorization before accepting or reinjecting any pending response:
        // if revoked while pending, terminate & reap immediately; subsequent late responses get SessionNotPending.
        let auth_class = self
            .permissions
            .read()
            .expect("permission policy lock poisoned")
            .authorize_and_classify(&expected.request);
        let side_effect = match auth_class {
            Ok(se) => se,
            Err(target) => {
                let step_seq = expected.step_seq;
                let out = self.terminate_immediately(TerminationReason::PermissionDenied {
                    step_seq,
                    target,
                });
                return Ok(SessionStep::Finished(out));
            }
        };

        if response.execution_id != expected.execution_id {
            return Err(ResponseRejectError::ExecutionMismatch);
        }

        if response.step_seq != expected.step_seq || response.request_id != expected.request_id {
            return Err(ResponseRejectError::StepOrIdMismatch {
                expected_step: expected.step_seq,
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

        if matches!(self.pending, PendingSlotState::ReadyToDispatch(_))
            && side_effect == SideEffectClass::Mutating
        {
            self.telemetry.mutating_dispatches =
                self.telemetry.mutating_dispatches.saturating_add(1);
            self.forbid_default_fallback = true;
        }
        self.pending = PendingSlotState::None;

        Ok(self.send_and_advance(outbound_frame))
    }

    fn send_and_advance(&mut self, outbound_frame: HostToWorkerFrame) -> SessionStep {
        let timeout = self.limits.host_step_watchdog_timeout();
        let cancel = self.cancel.clone();

        let send_res = self
            .worker
            .as_mut()
            .expect("active session must hold worker")
            .send_frame_with_watchdog(&outbound_frame, timeout, &cancel);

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
            .recv_frame_with_watchdog(timeout, &cancel);

        match recv_res {
            Ok(frame) => {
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

        let timeout = self.limits.host_step_watchdog_timeout();
        if let Err(err) = worker.send_frame_with_watchdog(&start_frame, timeout, &self.cancel) {
            worker.kill_and_reap();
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

        let frame_res = worker.recv_frame_with_watchdog(timeout, &self.cancel);
        self.worker = Some(worker);

        match frame_res {
            Ok(frame) => self.ingest_worker_frame(frame),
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

                let auth_res = self
                    .permissions
                    .read()
                    .expect("permission policy lock poisoned")
                    .authorize(&request);
                if let Err(target) = auth_res {
                    self.terminate_immediately(TerminationReason::PermissionDenied {
                        step_seq,
                        target,
                    });
                    return;
                }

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

                self.telemetry.yield_count = next_yield_count;
                self.pending = PendingSlotState::ReadyToDispatch(PendingRequestTicket {
                    execution_id,
                    step_seq,
                    request_id,
                    request,
                });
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
                    w.graceful_shutdown_or_kill();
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

        let cancel = CancellationToken::new();
        let timeout = self.limits.host_step_watchdog_timeout();
        worker
            .send_frame_with_watchdog(&frame, timeout, &cancel)
            .map_err(CandidateRejectError::WorkerFailure)?;

        let reply = worker
            .recv_frame_with_watchdog(timeout, &cancel)
            .map_err(CandidateRejectError::WorkerFailure)?;
        worker.graceful_shutdown_or_kill();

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

    /// Starts a controllable step-by-step `TurnSession` pinned to the currently active Program version.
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
        Ok(TurnSession::start(
            &self.executable,
            prog,
            input,
            self.limits.clone(),
            permissions,
            budget,
            cancel,
        ))
    }

    /// Executes a complete single turn end-to-end against `driver`, owning bounded wait polling,
    /// mid-wait cancellation and live permission revocation, single-dispatch ticket enforcement,
    /// and strict post-write / invalid-driver-response non-fallback termination.
    pub fn run_turn<D: TurnDriver>(
        &self,
        input: Value,
        permissions: SharedPermissions,
        budget: TurnBudget,
        cancel: CancellationToken,
        driver: &mut D,
    ) -> Result<TurnOutcome, &'static str> {
        let mut session =
            self.start_session(input, Arc::clone(&permissions), budget, cancel.clone())?;

        loop {
            let ticket = match session.claim_for_dispatch() {
                ClaimOutcome::Finished(outcome) => return Ok(outcome),
                ClaimOutcome::Claimed(ticket) => ticket,
            };

            let wait_timeout = self.limits.driver_wait_timeout();
            let wait_start = Instant::now();

            let dispatch_out =
                match driver.submit(&ticket.execution_id, ticket.step_seq, &ticket.request) {
                    DriverSubmission::Ready(out) => {
                        if wait_start.elapsed() > wait_timeout {
                            return Ok(session.terminate_immediately(
                                TerminationReason::DriverWaitTimeout {
                                    step_seq: ticket.step_seq,
                                    timeout_ms: self.limits.max_driver_wait_ms,
                                },
                            ));
                        }
                        out
                    }
                    DriverSubmission::Pending(mut pending_call) => {
                        loop {
                            if cancel.is_cancelled() {
                                pending_call.abort();
                                return Ok(
                                    session.terminate_immediately(TerminationReason::Cancelled)
                                );
                            }

                            // Check live permissions while awaiting driver response:
                            // revocation mid-wait aborts immediately without reinjection or settlement!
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

                            let elapsed = wait_start.elapsed();
                            if let Some(ready_out) = pending_call.poll(elapsed) {
                                break ready_out;
                            }

                            if elapsed >= wait_timeout {
                                pending_call.abort();
                                return Ok(session.terminate_immediately(
                                    TerminationReason::DriverWaitTimeout {
                                        step_seq: ticket.step_seq,
                                        timeout_ms: self.limits.max_driver_wait_ms,
                                    },
                                ));
                            }

                            let remaining = wait_timeout.saturating_sub(elapsed);
                            thread::sleep(remaining.min(Duration::from_millis(1)));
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
