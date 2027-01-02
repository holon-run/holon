use crate::driver::{
    BudgetConsumption, DriverDispatchOutcome, SharedPermissions, SideEffectClass, TurnBudget,
    TurnDriver,
};
use crate::limits::ScriptLimits;
use crate::protocol::{
    validate_value_bounds, HostToWorkerFrame, ProtocolError, RecoverableErrorPayload,
    ScriptRequest, WorkerFailureKind, WorkerToHostFrame,
};
use crate::subprocess::{
    sample_proc_memory, CancellationToken, ProcMemorySample, WorkerExecutable, WorkerSubprocess,
    WorkerTransportError,
};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Instant;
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

/// Validated immutable Program snapshot stored in memory.
#[derive(Debug, Clone)]
pub struct VerifiedProgram {
    pub version: u64,
    pub source: Arc<str>,
    pub source_sha256: String,
    pub validate_quickjs_init_us: u64,
    pub validate_js_us: u64,
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum CandidateRejectError {
    #[error("program source size ({actual} bytes) exceeds max_program_bytes ({max})")]
    SourceTooLarge { actual: usize, max: usize },
    #[error("candidate failed isolated worker validation ({kind:?}): {detail}")]
    InvalidProgram {
        kind: WorkerFailureKind,
        detail: String,
    },
    #[error("candidate validation worker failed or timed out: {0:?}")]
    WorkerFailure(WorkerTransportError),
}

/// Reason an active turn terminated without producing a normal return candidate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerminationReason {
    Cancelled,
    PermissionDenied {
        step_seq: u32,
        detail: String,
    },
    BudgetExhausted {
        step_seq: u32,
        detail: String,
    },
    YieldLimitExceeded {
        step_seq: u32,
        max_yields: u32,
    },
    UncertainWriteOutcome {
        step_seq: u32,
        tool_name: String,
        detail: String,
    },
    ScriptFailure {
        kind: WorkerFailureKind,
        detail: String,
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
///
/// Note: `Completed.candidate_value` is a turn candidate only — it does NOT directly send
/// external messages, acknowledge delivery, or mark a WorkItem complete.
#[derive(Debug, Clone, PartialEq)]
pub enum TurnOutcome {
    Completed {
        candidate_value: Value,
        telemetry: TurnTelemetry,
    },
    Terminated {
        reason: TerminationReason,
        /// `false` once any mutating request was dispatched (forbids blind re-run or fallback to default model).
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

/// Rejection error when a duplicate, stale, cross-execution, out-of-order, or oversized
/// response is presented to `TurnSession` (guaranteed NOT to advance the Generator).
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum ResponseRejectError {
    #[error("execution is already finished or terminated; late response ignored")]
    SessionNotPending,
    #[error("cross-execution response rejected (expected {expected}, got {actual})")]
    ExecutionMismatch { expected: String, actual: String },
    #[error("duplicate, stale, or out-of-order response step (expected step {expected_step} / {expected_id}, got step {actual_step} / {actual_id})")]
    StepOrIdMismatch {
        expected_step: u32,
        expected_id: String,
        actual_step: u32,
        actual_id: String,
    },
    #[error("response payload violated size or depth bounds: {0}")]
    InvalidPayloadBounds(ProtocolError),
}

#[derive(Debug, Clone, PartialEq)]
pub enum SessionStep {
    Pending(PendingRequestTicket),
    Finished(TurnOutcome),
}

/// Controllable single-turn execution session bound to ONE dedicated Worker subprocess
/// and ONE live QuickJS Generator instance.
pub struct TurnSession {
    program: Arc<VerifiedProgram>,
    limits: ScriptLimits,
    permissions: SharedPermissions,
    budget: TurnBudget,
    cancel: CancellationToken,
    worker: Option<WorkerSubprocess>,
    pending: Option<PendingRequestTicket>,
    finished: Option<TurnOutcome>,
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
        let turn_started_at = Instant::now();

        let telemetry = TurnTelemetry {
            execution_id: execution_id.clone(),
            program_version: program.version,
            ..TurnTelemetry::default()
        };

        let mut session = Self {
            program,
            limits,
            permissions,
            budget,
            cancel,
            worker: None,
            pending: None,
            finished: None,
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
        if let Some(ref ticket) = self.pending {
            return SessionStep::Pending(ticket.clone());
        }
        unreachable!("TurnSession is always either Pending or Finished")
    }

    /// Force-terminates the active turn (e.g. operator interjection, cancellation, or UncertainWriteOutcome)
    /// and immediately kills & reaps the Worker subprocess without calling `gen.throw`.
    pub fn terminate_immediately(&mut self, reason: TerminationReason) -> TurnOutcome {
        self.pending = None;
        if let Some(mut w) = self.worker.take() {
            w.kill_and_reap();
        }
        if let Some(ref existing) = self.finished {
            return existing.clone();
        }
        self.telemetry.host_total_us = self.turn_started_at.elapsed().as_micros() as u64;
        let outcome = TurnOutcome::Terminated {
            reason,
            fallback_to_default_allowed: self.telemetry.mutating_dispatches == 0,
            telemetry: self.telemetry.clone(),
        };
        self.finished = Some(outcome.clone());
        outcome
    }

    /// Records that the parent host is about to dispatch the currently pending request to a driver.
    /// Marks mutating tool dispatches so any subsequent failure forbids automatic fallback/re-run.
    pub fn mark_pending_dispatched(&mut self, side_effect: SideEffectClass) {
        if side_effect == SideEffectClass::Mutating {
            self.telemetry.mutating_dispatches =
                self.telemetry.mutating_dispatches.saturating_add(1);
        }
    }

    /// Validates and delivers a response for the single pending request, advancing the live Generator.
    ///
    /// Duplicate, stale, cross-execution, out-of-order, late, or oversized responses return
    /// `Err(ResponseRejectError)` WITHOUT sending any frame or advancing the Generator.
    pub fn submit_response(
        &mut self,
        response: SessionResponse,
    ) -> Result<SessionStep, ResponseRejectError> {
        if self.cancel.is_cancelled() {
            let out = self.terminate_immediately(TerminationReason::Cancelled);
            return Ok(SessionStep::Finished(out));
        }

        if self.finished.is_some() {
            return Err(ResponseRejectError::SessionNotPending);
        }

        let Some(ref expected) = self.pending else {
            return Err(ResponseRejectError::SessionNotPending);
        };

        if response.execution_id != expected.execution_id {
            return Err(ResponseRejectError::ExecutionMismatch {
                expected: expected.execution_id.clone(),
                actual: response.execution_id,
            });
        }

        if response.step_seq != expected.step_seq || response.request_id != expected.request_id {
            return Err(ResponseRejectError::StepOrIdMismatch {
                expected_step: expected.step_seq,
                expected_id: expected.request_id.clone(),
                actual_step: response.step_seq,
                actual_id: response.request_id,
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
                let err_val = serde_json::to_value(&err)
                    .map_err(|e| ProtocolError::MalformedJson(e.to_string()))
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

        // Consume the single pending ticket strictly once.
        self.pending = None;

        let send_res = self
            .worker
            .as_mut()
            .expect("active session must hold worker")
            .send_frame(&outbound_frame);

        if let Err(transport_err) = send_res {
            let out = self.terminate_immediately(TerminationReason::WorkerTransport(transport_err));
            return Ok(SessionStep::Finished(out));
        }

        let timeout = self.limits.host_step_watchdog_timeout();
        let cancel = self.cancel.clone();
        let recv_res = self
            .worker
            .as_mut()
            .expect("active session must hold worker")
            .recv_frame_with_watchdog(timeout, &cancel);

        match recv_res {
            Ok(frame) => {
                self.ingest_worker_frame(frame);
                Ok(self.current_step())
            }
            Err(WorkerTransportError::Cancelled) => {
                let out = self.terminate_immediately(TerminationReason::Cancelled);
                Ok(SessionStep::Finished(out))
            }
            Err(err) => {
                let out = self.terminate_immediately(TerminationReason::WorkerTransport(err));
                Ok(SessionStep::Finished(out))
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
            source: self.program.source.to_string(),
            input,
            limits: self.limits.clone(),
        };

        if let Err(err) = worker.send_frame(&start_frame) {
            worker.kill_and_reap();
            self.terminate_immediately(TerminationReason::WorkerTransport(err));
            return;
        }

        let timeout = self.limits.host_step_watchdog_timeout();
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
                if execution_id != self.telemetry.execution_id || step_seq != expected_seq {
                    self.terminate_immediately(TerminationReason::ScriptFailure {
                        kind: WorkerFailureKind::ProtocolViolation,
                        detail: format!(
                            "worker frame execution/step mismatch (expected {}/{}, got {}/{})",
                            self.telemetry.execution_id, expected_seq, execution_id, step_seq
                        ),
                    });
                    return;
                }

                // Parent re-validates request type, params, length, and depth independently.
                if let Err(err) = request.validate(&self.limits) {
                    self.terminate_immediately(TerminationReason::ScriptFailure {
                        kind: WorkerFailureKind::InvalidRequest,
                        detail: err.to_string(),
                    });
                    return;
                }

                // Enforce yield count ceiling (`64`).
                let next_yield_count = self.telemetry.yield_count.saturating_add(1);
                if next_yield_count > self.limits.max_yield_requests {
                    self.terminate_immediately(TerminationReason::YieldLimitExceeded {
                        step_seq,
                        max_yields: self.limits.max_yield_requests,
                    });
                    return;
                }

                // Enforce live permission policy BEFORE granting pending ticket (non-catchable termination on denial).
                let auth_res = self
                    .permissions
                    .read()
                    .expect("permission policy lock poisoned")
                    .authorize(&request);
                if let Err(denial) = auth_res {
                    self.terminate_immediately(TerminationReason::PermissionDenied {
                        step_seq,
                        detail: denial,
                    });
                    return;
                }

                // Enforce shared turn budget across `think` and `tool` BEFORE granting pending ticket.
                if let Err(exhausted) = self
                    .budget
                    .try_consume(&mut self.telemetry.budget_used, &request)
                {
                    self.terminate_immediately(TerminationReason::BudgetExhausted {
                        step_seq,
                        detail: exhausted,
                    });
                    return;
                }

                self.telemetry.yield_count = next_yield_count;
                self.pending = Some(PendingRequestTicket {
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

                if execution_id != self.telemetry.execution_id
                    || total_yields != self.telemetry.yield_count
                {
                    self.terminate_immediately(TerminationReason::ScriptFailure {
                        kind: WorkerFailureKind::ProtocolViolation,
                        detail: "worker Completed envelope mismatched execution_id or yield count"
                            .to_string(),
                    });
                    return;
                }

                if let Err(err) = validate_value_bounds(&value, &self.limits) {
                    self.terminate_immediately(TerminationReason::ScriptFailure {
                        kind: WorkerFailureKind::PayloadLimitExceeded,
                        detail: err.to_string(),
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
                detail,
                cumulative_js_us,
                ..
            } => {
                self.telemetry.cumulative_js_us = cumulative_js_us;
                self.terminate_immediately(TerminationReason::ScriptFailure { kind, detail });
            }
            WorkerToHostFrame::CandidateValid { .. }
            | WorkerToHostFrame::CandidateInvalid { .. } => {
                self.terminate_immediately(TerminationReason::ScriptFailure {
                    kind: WorkerFailureKind::ProtocolViolation,
                    detail: "unexpected CandidateValidation frame during active turn".to_string(),
                });
            }
        }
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

    pub fn with_default_worker(limits: ScriptLimits) -> Result<Self, String> {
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
    /// without dispatching any business requests. On failure or timeout, retains the existing
    /// active version untouched; on success, atomically switches the active version for new turns.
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

        let req_id = format!("cand_{}", NEXT_EXECUTION_SEQ.fetch_add(1, Ordering::SeqCst));
        let frame = HostToWorkerFrame::ValidateCandidate {
            request_id: req_id.clone(),
            source: source.clone(),
            limits: self.limits.clone(),
        };

        worker
            .send_frame(&frame)
            .map_err(CandidateRejectError::WorkerFailure)?;

        let cancel = CancellationToken::new();
        let reply = worker
            .recv_frame_with_watchdog(self.limits.host_step_watchdog_timeout(), &cancel)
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
            WorkerToHostFrame::CandidateInvalid { kind, detail, .. } => {
                Err(CandidateRejectError::InvalidProgram { kind, detail })
            }
            other => Err(CandidateRejectError::InvalidProgram {
                kind: WorkerFailureKind::ProtocolViolation,
                detail: format!("unexpected validation reply frame: {:?}", other),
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
    ) -> Result<TurnSession, String> {
        let prog = self
            .active_program()
            .ok_or_else(|| "no active VerifiedProgram published on ProgramHost".to_string())?;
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

    /// Executes a complete single turn end-to-end against `driver`, enforcing live permissions,
    /// shared budgets, driver wait timeout, cancellation, and post-write non-retry semantics.
    pub fn run_turn<D: TurnDriver>(
        &self,
        input: Value,
        permissions: SharedPermissions,
        budget: TurnBudget,
        cancel: CancellationToken,
        driver: &mut D,
    ) -> Result<TurnOutcome, String> {
        let mut session =
            self.start_session(input, Arc::clone(&permissions), budget, cancel.clone())?;

        loop {
            match session.current_step() {
                SessionStep::Finished(outcome) => return Ok(outcome),
                SessionStep::Pending(ticket) => {
                    if cancel.is_cancelled() {
                        return Ok(session.terminate_immediately(TerminationReason::Cancelled));
                    }

                    let side_effect = {
                        let perms = permissions.read().expect("permissions lock poisoned");
                        perms.side_effect_of(&ticket.request)
                    };
                    session.mark_pending_dispatched(side_effect);

                    let wait_start = Instant::now();
                    let dispatch_out =
                        driver.dispatch(&ticket.execution_id, ticket.step_seq, &ticket.request);
                    let wait_elapsed = wait_start.elapsed();

                    if cancel.is_cancelled() {
                        return Ok(session.terminate_immediately(TerminationReason::Cancelled));
                    }

                    if wait_elapsed > self.limits.driver_wait_timeout() {
                        return Ok(session.terminate_immediately(
                            TerminationReason::DriverWaitTimeout {
                                step_seq: ticket.step_seq,
                                timeout_ms: self.limits.max_driver_wait_ms,
                            },
                        ));
                    }

                    match dispatch_out {
                        DriverDispatchOutcome::Resolve(val) => {
                            let _ = session.submit_response(SessionResponse {
                                execution_id: ticket.execution_id,
                                step_seq: ticket.step_seq,
                                request_id: ticket.request_id,
                                payload: SessionResponsePayload::Value(val),
                            });
                        }
                        DriverDispatchOutcome::RecoverableError(err) => {
                            let _ = session.submit_response(SessionResponse {
                                execution_id: ticket.execution_id,
                                step_seq: ticket.step_seq,
                                request_id: ticket.request_id,
                                payload: SessionResponsePayload::RecoverableError(err),
                            });
                        }
                        DriverDispatchOutcome::UncertainWriteOutcome { detail } => {
                            let tool_name = match &ticket.request {
                                ScriptRequest::Tool { name, .. } => name.clone(),
                                ScriptRequest::Think { .. } => "think".to_string(),
                            };
                            return Ok(session.terminate_immediately(
                                TerminationReason::UncertainWriteOutcome {
                                    step_seq: ticket.step_seq,
                                    tool_name,
                                    detail,
                                },
                            ));
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
