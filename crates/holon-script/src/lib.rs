//! Bounded QuickJS Generator host and isolated internal worker subprocess protocol (#6203).
//!
//! Runtime worker spawning requires **Linux** (`O_NONBLOCK` + `poll(POLLOUT)` bounded pipe writes,
//! `PR_SET_PDEATHSIG`, and provably complete inherited-FD `CLOEXEC` isolation via `close_range` or
//! `/proc/self/fd` `SYS_getdents64`). Non-Linux Unix and non-Unix targets compile cleanly and fail
//! closed on worker spawn (`WorkerTransportError::SpawnFailed` / `BoundedIoUnsupported`).

pub mod driver;
pub mod host;
pub mod limits;
pub mod metrics;
pub mod protocol;
pub mod subprocess;
pub mod worker;

pub use driver::{
    BudgetConsumption, BudgetLimitKind, CountingFakeDriver, DriverDispatchOutcome,
    DriverSubmission, FakeStepRule, PendingDriverCall, PermissionPolicy, PermissionTarget,
    RecordedCallKind, RecordedDriverCall, SharedPermissions, SideEffectClass, TurnBudget,
    TurnDriver,
};
pub use host::{
    CandidateRejectError, PendingRequestTicket, ProgramHost, ResponseRejectError, SessionResponse,
    SessionResponsePayload, SessionStep, TerminationReason, TurnOutcome, TurnSession,
    TurnTelemetry, VerifiedProgram,
};
pub use limits::{ScriptLimits, HARD_MAX_BOOTSTRAP_FRAME_BYTES};
pub use metrics::{
    measure_bounded_worker_costs, HostCostReport, LatencyDistributionUs, MemoryFootprintSample,
};
pub use protocol::{
    expected_step_request_id, DiagnosticPhase, InvalidRequestCode, ProtocolError,
    RecoverableErrorKind, RecoverableErrorPayload, ScriptDiagnosticCode, ScriptRequest,
    WorkerFailureKind,
};
pub use subprocess::{
    probe_pid_state, sample_proc_memory, CancellationToken, ProcMemorySample, ProcessAliveState,
    WorkerExecutable, WorkerSubprocess, WorkerTransportError,
};
pub use worker::{
    maybe_run_from_args_os, maybe_run_internal_worker_from_env, run_stdio_worker,
    INTERNAL_WORKER_SUBCOMMAND,
};
