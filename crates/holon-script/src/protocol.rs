use crate::limits::ScriptLimits;
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::Value;
use std::io::{self, Read, Write};
use thiserror::Error;

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum ProtocolError {
    #[error("unexpected EOF reading protocol frame")]
    UnexpectedEof,
    #[error("frame length {length} invalid or exceeds max_frame_bytes ({max})")]
    FrameSizeOutOfBounds { length: usize, max: usize },
    #[error("I/O error on worker pipe: {0}")]
    Io(String),
    #[error("malformed protocol JSON frame: {0}")]
    MalformedJson(String),
    #[error("payload size ({actual} bytes) exceeds max_payload_bytes ({max})")]
    PayloadTooLarge { actual: usize, max: usize },
    #[error("JSON nesting depth exceeds max_json_depth ({max})")]
    DepthExceeded { max: usize },
    #[error("invalid script request: {0}")]
    InvalidRequest(String),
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
                        "tool name must be a trimmed non-empty string <= 128 bytes".to_string(),
                    ));
                }
                if !name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b':'))
                {
                    return Err(ProtocolError::InvalidRequest(
                        "tool name contains invalid characters".to_string(),
                    ));
                }
                if !args.is_object() {
                    return Err(ProtocolError::InvalidRequest(
                        "tool args must be a JSON object".to_string(),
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

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum HostToWorkerFrame {
    ValidateCandidate {
        request_id: String,
        source: String,
        limits: ScriptLimits,
    },
    StartTurn {
        execution_id: String,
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

#[derive(Debug, Clone, Serialize, Deserialize)]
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
        detail: String,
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
        detail: String,
        cumulative_js_us: u64,
    },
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
    let bytes = serde_json::to_vec(val).map_err(|e| ProtocolError::MalformedJson(e.to_string()))?;
    if bytes.len() > limits.max_payload_bytes {
        return Err(ProtocolError::PayloadTooLarge {
            actual: bytes.len(),
            max: limits.max_payload_bytes,
        });
    }
    Ok(bytes.len())
}

/// Writes a 4-byte big-endian length-prefixed JSON frame, rejecting oversized frames before I/O.
pub fn write_bounded_frame<W: Write, T: Serialize>(
    writer: &mut W,
    frame: &T,
    max_frame_bytes: usize,
) -> Result<usize, ProtocolError> {
    let payload =
        serde_json::to_vec(frame).map_err(|e| ProtocolError::MalformedJson(e.to_string()))?;
    if payload.is_empty() || payload.len() > max_frame_bytes || payload.len() > u32::MAX as usize {
        return Err(ProtocolError::FrameSizeOutOfBounds {
            length: payload.len(),
            max: max_frame_bytes,
        });
    }
    let header = (payload.len() as u32).to_be_bytes();
    writer
        .write_all(&header)
        .map_err(|e| ProtocolError::Io(e.to_string()))?;
    writer
        .write_all(&payload)
        .map_err(|e| ProtocolError::Io(e.to_string()))?;
    writer
        .flush()
        .map_err(|e| ProtocolError::Io(e.to_string()))?;
    Ok(payload.len())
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
        Err(e) => return Err(ProtocolError::Io(e.to_string())),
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
        _ => ProtocolError::Io(e.to_string()),
    })?;

    serde_json::from_slice(&buf).map_err(|e| ProtocolError::MalformedJson(e.to_string()))
}

#[cfg(test)]
mod tests;
