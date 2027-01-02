use crate::limits::ScriptLimits;
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::Value;
use std::fmt;
use std::io::{self, Read, Write};
use thiserror::Error;

/// Fixed execution phase attached to protocol and script diagnostics.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DiagnosticPhase {
    CandidateValidation,
    TurnBootstrap,
    TurnStep,
    TurnCompletion,
}

/// Controlled classification for invalid script-constructed requests (never echoes raw JS data).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum InvalidRequestCode {
    NonRequestYield,
    MissingThinkInput,
    NonSerializableThinkInput,
    InvalidToolName,
    NonObjectToolArgs,
    NonSerializableToolArgs,
    UnknownRequestKind,
}

/// Controlled diagnostic code emitted by the QuickJS worker without exposing raw inputs,
/// model answers, credentials, exception messages, or JS stack traces.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ScriptDiagnosticCode {
    ControllerInitFailed,
    ModuleSyntaxOrLoadError,
    MissingOrNonFunctionMain,
    NonGeneratorMain,
    GeneratorCreationFailed,
    UncaughtJsException,
    InvalidReturnValue,
    InvalidYieldRequest,
    SingleStepCpuLimitExceeded,
    TurnCpuLimitExceeded,
    HeapMemoryLimitExceeded,
    CallStackLimitExceeded,
    ProgramSizeExceeded,
    PayloadBoundsExceeded,
    BackgroundMicrotaskForbidden,
    TopLevelAwaitForbidden,
    UnexpectedInitialFrame,
    UnexpectedResumeFrame,
    UnexpectedFrameInCandidateValidation,
    UnexpectedFrameInActiveTurn,
    EnvelopeMismatch,
    MalformedWireFrame,
}

/// Controlled protocol/bounds errors containing only structural/numeric fields (zero raw payloads).
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum ProtocolError {
    #[error("unexpected EOF reading protocol frame")]
    UnexpectedEof,
    #[error("frame length {length} invalid or exceeds max_frame_bytes ({max})")]
    FrameSizeOutOfBounds { length: usize, max: usize },
    #[error("I/O error on worker pipe ({kind:?})")]
    Io { kind: io::ErrorKind },
    #[error("malformed protocol JSON frame at line {line}, column {column}")]
    MalformedJson { line: usize, column: usize },
    #[error("payload size ({actual} bytes) exceeds max_payload_bytes ({max})")]
    PayloadTooLarge { actual: usize, max: usize },
    #[error("JSON nesting depth exceeds max_json_depth ({max})")]
    DepthExceeded { max: usize },
    #[error("invalid script request ({0:?})")]
    InvalidRequest(InvalidRequestCode),
}

/// Derives the deterministic per-step `request_id` bound to `(execution_id, request_nonce, step_seq)`.
/// Both parent and worker compute and verify this exact token instead of blindly trusting wire text.
pub fn expected_step_request_id(execution_id: &str, request_nonce: &str, step_seq: u32) -> String {
    format!("{}:{}:req:{}", execution_id, request_nonce, step_seq)
}

/// Request yielded by `export function* main(self, input)` to the parent host.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ScriptRequest {
    Think { input: Value },
    Tool { name: String, args: Value },
}

impl ScriptRequest {
    pub fn kind_name(&self) -> &'static str {
        match self {
            Self::Think { .. } => "think",
            Self::Tool { .. } => "tool",
        }
    }

    /// Validates request structure, payload byte bounds, and JSON nesting depth.
    pub fn validate(&self, limits: &ScriptLimits) -> Result<(), ProtocolError> {
        match self {
            Self::Think { input } => {
                validate_value_bounds(input, limits)?;
            }
            Self::Tool { name, args } => {
                let trimmed = name.trim();
                if trimmed.is_empty() || name.len() > 128 || name != trimmed {
                    return Err(ProtocolError::InvalidRequest(
                        InvalidRequestCode::InvalidToolName,
                    ));
                }
                if !name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b':'))
                {
                    return Err(ProtocolError::InvalidRequest(
                        InvalidRequestCode::InvalidToolName,
                    ));
                }
                if !args.is_object() {
                    return Err(ProtocolError::InvalidRequest(
                        InvalidRequestCode::NonObjectToolArgs,
                    ));
                }
                validate_value_bounds(args, limits)?;
            }
        }
        Ok(())
    }
}

/// Recoverable business error injected back into the Generator via `gen.throw(error)`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RecoverableErrorPayload {
    pub kind: RecoverableErrorKind,
    pub code: String,
    pub message: String,
    pub retryable: bool,
}

impl RecoverableErrorPayload {
    pub fn validate(&self, limits: &ScriptLimits) -> Result<(), ProtocolError> {
        if self.code.is_empty() || self.code.len() > 128 {
            return Err(ProtocolError::PayloadTooLarge {
                actual: self.code.len(),
                max: 128,
            });
        }
        let encoded = serde_json::to_vec(self).map_err(|e| ProtocolError::MalformedJson {
            line: e.line(),
            column: e.column(),
        })?;
        if encoded.len() > limits.max_payload_bytes {
            return Err(ProtocolError::PayloadTooLarge {
                actual: encoded.len(),
                max: limits.max_payload_bytes,
            });
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RecoverableErrorKind {
    ToolBusinessError,
    RecoverableModelError,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum WorkerFailureKind {
    InvalidEntrypoint,
    ModuleLoadError,
    UncaughtException,
    InvalidRequest,
    ProtocolViolation,
    SingleStepCpuTimeout,
    TurnCpuTimeout,
    MemoryLimitExceeded,
    StackLimitExceeded,
    PayloadLimitExceeded,
    BackgroundJobForbidden,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum HostToWorkerFrame {
    ValidateCandidate {
        request_id: String,
        source: String,
        limits: ScriptLimits,
    },
    StartTurn {
        execution_id: String,
        request_nonce: String,
        source: String,
        input: Value,
        limits: ScriptLimits,
    },
    ResumeValue {
        execution_id: String,
        step_seq: u32,
        request_id: String,
        value: Value,
    },
    ResumeThrow {
        execution_id: String,
        step_seq: u32,
        request_id: String,
        error: RecoverableErrorPayload,
    },
    Shutdown,
}

impl fmt::Debug for HostToWorkerFrame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ValidateCandidate { source, .. } => f
                .debug_struct("HostToWorkerFrame::ValidateCandidate")
                .field("source_bytes", &source.len())
                .finish(),
            Self::StartTurn {
                execution_id,
                source,
                ..
            } => f
                .debug_struct("HostToWorkerFrame::StartTurn")
                .field("execution_id", execution_id)
                .field("source_bytes", &source.len())
                .finish(),
            Self::ResumeValue {
                execution_id,
                step_seq,
                ..
            } => f
                .debug_struct("HostToWorkerFrame::ResumeValue")
                .field("execution_id", execution_id)
                .field("step_seq", step_seq)
                .finish(),
            Self::ResumeThrow {
                execution_id,
                step_seq,
                error,
                ..
            } => f
                .debug_struct("HostToWorkerFrame::ResumeThrow")
                .field("execution_id", execution_id)
                .field("step_seq", step_seq)
                .field("error_kind", &error.kind)
                .finish(),
            Self::Shutdown => f.write_str("HostToWorkerFrame::Shutdown"),
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum WorkerToHostFrame {
    CandidateValid {
        request_id: String,
        worker_pid: u32,
        quickjs_init_us: u64,
        validate_js_us: u64,
        quickjs_heap_bytes: u64,
    },
    CandidateInvalid {
        request_id: String,
        kind: WorkerFailureKind,
        code: ScriptDiagnosticCode,
    },
    Yielded {
        execution_id: String,
        worker_pid: u32,
        step_seq: u32,
        request_id: String,
        request: ScriptRequest,
        quickjs_init_us: u64,
        step_js_us: u64,
        cumulative_js_us: u64,
        quickjs_heap_bytes: u64,
    },
    Completed {
        execution_id: String,
        worker_pid: u32,
        total_yields: u32,
        value: Value,
        quickjs_init_us: u64,
        step_js_us: u64,
        cumulative_js_us: u64,
        quickjs_heap_bytes: u64,
    },
    Failed {
        execution_id: Option<String>,
        worker_pid: u32,
        kind: WorkerFailureKind,
        code: ScriptDiagnosticCode,
        cumulative_js_us: u64,
    },
}

impl fmt::Debug for WorkerToHostFrame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CandidateValid {
                worker_pid,
                validate_js_us,
                ..
            } => f
                .debug_struct("WorkerToHostFrame::CandidateValid")
                .field("worker_pid", worker_pid)
                .field("validate_js_us", validate_js_us)
                .finish(),
            Self::CandidateInvalid { kind, code, .. } => f
                .debug_struct("WorkerToHostFrame::CandidateInvalid")
                .field("kind", kind)
                .field("code", code)
                .finish(),
            Self::Yielded {
                worker_pid,
                step_seq,
                request,
                ..
            } => f
                .debug_struct("WorkerToHostFrame::Yielded")
                .field("worker_pid", worker_pid)
                .field("step_seq", step_seq)
                .field("request_kind", &request.kind_name())
                .finish(),
            Self::Completed {
                worker_pid,
                total_yields,
                ..
            } => f
                .debug_struct("WorkerToHostFrame::Completed")
                .field("worker_pid", worker_pid)
                .field("total_yields", total_yields)
                .finish(),
            Self::Failed {
                worker_pid,
                kind,
                code,
                ..
            } => f
                .debug_struct("WorkerToHostFrame::Failed")
                .field("worker_pid", worker_pid)
                .field("kind", kind)
                .field("code", code)
                .finish(),
        }
    }
}

pub fn check_json_depth(val: &Value, max_depth: usize) -> Result<(), ProtocolError> {
    fn walk(v: &Value, depth: usize, max_depth: usize) -> Result<(), ProtocolError> {
        if depth > max_depth {
            return Err(ProtocolError::DepthExceeded { max: max_depth });
        }
        match v {
            Value::Array(arr) => {
                for item in arr {
                    walk(item, depth + 1, max_depth)?;
                }
            }
            Value::Object(map) => {
                for item in map.values() {
                    walk(item, depth + 1, max_depth)?;
                }
            }
            _ => {}
        }
        Ok(())
    }
    walk(val, 0, max_depth)
}

pub fn validate_value_bounds(val: &Value, limits: &ScriptLimits) -> Result<usize, ProtocolError> {
    check_json_depth(val, limits.max_json_depth)?;
    let bytes = serde_json::to_vec(val).map_err(|e| ProtocolError::MalformedJson {
        line: e.line(),
        column: e.column(),
    })?;
    if bytes.len() > limits.max_payload_bytes {
        return Err(ProtocolError::PayloadTooLarge {
            actual: bytes.len(),
            max: limits.max_payload_bytes,
        });
    }
    Ok(bytes.len())
}

/// Encodes a 4-byte big-endian length-prefixed JSON frame into a `Vec<u8>`, enforcing `max_frame_bytes`.
pub fn encode_bounded_frame<T: Serialize>(
    frame: &T,
    max_frame_bytes: usize,
) -> Result<Vec<u8>, ProtocolError> {
    let payload = serde_json::to_vec(frame).map_err(|e| ProtocolError::MalformedJson {
        line: e.line(),
        column: e.column(),
    })?;
    if payload.is_empty() || payload.len() > max_frame_bytes || payload.len() > u32::MAX as usize {
        return Err(ProtocolError::FrameSizeOutOfBounds {
            length: payload.len(),
            max: max_frame_bytes,
        });
    }
    let mut wire = Vec::with_capacity(4 + payload.len());
    wire.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    wire.extend_from_slice(&payload);
    Ok(wire)
}

/// Writes a 4-byte big-endian length-prefixed JSON frame synchronously (used inside worker stdout).
pub fn write_bounded_frame<W: Write, T: Serialize>(
    writer: &mut W,
    frame: &T,
    max_frame_bytes: usize,
) -> Result<usize, ProtocolError> {
    let wire = encode_bounded_frame(frame, max_frame_bytes)?;
    let payload_len = wire.len() - 4;
    writer
        .write_all(&wire)
        .map_err(|e| ProtocolError::Io { kind: e.kind() })?;
    writer
        .flush()
        .map_err(|e| ProtocolError::Io { kind: e.kind() })?;
    Ok(payload_len)
}

/// Reads a 4-byte big-endian length-prefixed JSON frame, checking length BEFORE buffer allocation.
pub fn read_bounded_frame<R: Read, T: DeserializeOwned>(
    reader: &mut R,
    max_frame_bytes: usize,
) -> Result<T, ProtocolError> {
    let mut header = [0u8; 4];
    match reader.read_exact(&mut header) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => {
            return Err(ProtocolError::UnexpectedEof);
        }
        Err(e) => return Err(ProtocolError::Io { kind: e.kind() }),
    }

    let len = u32::from_be_bytes(header) as usize;
    if len == 0 || len > max_frame_bytes {
        return Err(ProtocolError::FrameSizeOutOfBounds {
            length: len,
            max: max_frame_bytes,
        });
    }

    let mut buf = vec![0u8; len];
    reader.read_exact(&mut buf).map_err(|e| match e.kind() {
        io::ErrorKind::UnexpectedEof => ProtocolError::UnexpectedEof,
        kind => ProtocolError::Io { kind },
    })?;

    serde_json::from_slice(&buf).map_err(|e| ProtocolError::MalformedJson {
        line: e.line(),
        column: e.column(),
    })
}

#[cfg(test)]
mod tests;
