use std::{
    collections::VecDeque,
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime},
};

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use super::{ProviderStreamReadError, ReqwestTransportDiagnostics};
use crate::utf8::IncrementalUtf8LossyDecoder;

static PROVIDER_HTTP_TRACE_SEQ: AtomicU64 = AtomicU64::new(1);

const PROVIDER_HTTP_TRACE_ENV: &str = "HOLON_PROVIDER_HTTP_TRACE";
const PROVIDER_HTTP_FAILURE_TRACE_ENV: &str = "HOLON_PROVIDER_HTTP_FAILURE_TRACE";
const PROVIDER_HTTP_FAILURE_TRACE_MAX_EVENTS: usize = 256;
const PROVIDER_HTTP_FAILURE_TRACE_MAX_BYTES: usize = 256 * 1024;
const PROVIDER_HTTP_FAILURE_TRACE_HEAD_STREAM_MAX_EVENTS: usize = 16;
const PROVIDER_HTTP_FAILURE_TRACE_HEAD_STREAM_MAX_BYTES: usize = 32 * 1024;
const PROVIDER_HTTP_FAILURE_TRACE_MAX_REQUEST_BYTES_UNDER_PRESSURE: usize = 64 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProviderHttpTraceDiagnostics {
    #[serde(default)]
    pub capture_id: String,
    pub mode: String,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProviderHttpTraceMode {
    All,
    FailureOnly,
}

impl ProviderHttpTraceMode {
    fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::FailureOnly => "failure_only",
        }
    }
}

#[derive(Clone, Debug)]
pub struct ProviderHttpTrace {
    home_dir: PathBuf,
    mode: ProviderHttpTraceMode,
}

#[derive(Clone, Debug)]
pub struct ProviderHttpTraceRequest {
    inner: Arc<Mutex<ProviderHttpTraceRequestState>>,
}

#[derive(Debug)]
struct ProviderHttpTraceRequestState {
    home_dir: PathBuf,
    mode: ProviderHttpTraceMode,
    agent_id: String,
    sequence: u64,
    file_path: Option<PathBuf>,
    failure_buffer: FailureOnlyTraceBuffer,
    stream_text_decoder: IncrementalUtf8LossyDecoder,
    started_at: Instant,
    response_headers_at: Option<Duration>,
    first_body_chunk_at: Option<Duration>,
    last_progress_at: Option<Duration>,
    stream_body_bytes_received: u64,
    stream_chunk_count: u64,
    sse_event_count: Option<u64>,
    body_read_completed_at: Option<Duration>,
    completed_body_bytes: Option<usize>,
    timeout_policy: Option<Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TraceEventRetention {
    PinnedHead,
    StreamWindow,
    PinnedTail,
}

#[derive(Debug, Clone)]
struct BufferedTraceEvent {
    event: Value,
    serialized_bytes: usize,
}

#[derive(Debug, Default)]
struct FailureOnlyTraceBuffer {
    pinned_head: Vec<BufferedTraceEvent>,
    head_stream: Vec<BufferedTraceEvent>,
    head_stream_bytes: usize,
    head_stream_closed: bool,
    tail_stream: VecDeque<BufferedTraceEvent>,
    pinned_tail: Vec<BufferedTraceEvent>,
    total_bytes: usize,
    evicted_event_count: u64,
    evicted_bytes: u64,
}

impl FailureOnlyTraceBuffer {
    fn total_events(&self) -> usize {
        self.pinned_head.len()
            + self.head_stream.len()
            + self.tail_stream.len()
            + self.pinned_tail.len()
    }

    fn pinned_bytes(&self) -> usize {
        self.pinned_head
            .iter()
            .chain(self.pinned_tail.iter())
            .map(|entry| entry.serialized_bytes)
            .sum()
    }

    fn clear(&mut self) {
        self.pinned_head.clear();
        self.head_stream.clear();
        self.head_stream_bytes = 0;
        self.head_stream_closed = false;
        self.tail_stream.clear();
        self.pinned_tail.clear();
        self.total_bytes = 0;
    }

    fn iter(&self) -> impl Iterator<Item = &Value> {
        self.pinned_head
            .iter()
            .chain(self.head_stream.iter())
            .chain(self.tail_stream.iter())
            .chain(self.pinned_tail.iter())
            .map(|entry| &entry.event)
    }

    fn push(&mut self, event: Value) {
        let retention = classify_trace_event_retention(&event);
        let serialized_bytes = serialized_event_bytes(&event);
        let entry = BufferedTraceEvent {
            event,
            serialized_bytes,
        };
        self.total_bytes = self.total_bytes.saturating_add(entry.serialized_bytes);
        match retention {
            TraceEventRetention::PinnedHead => self.pinned_head.push(entry),
            TraceEventRetention::PinnedTail => self.pinned_tail.push(entry),
            TraceEventRetention::StreamWindow => {
                if !self.head_stream_closed
                    && self.head_stream.len() < PROVIDER_HTTP_FAILURE_TRACE_HEAD_STREAM_MAX_EVENTS
                    && self
                        .head_stream_bytes
                        .saturating_add(entry.serialized_bytes)
                        <= PROVIDER_HTTP_FAILURE_TRACE_HEAD_STREAM_MAX_BYTES
                {
                    self.head_stream_bytes = self
                        .head_stream_bytes
                        .saturating_add(entry.serialized_bytes);
                    self.head_stream.push(entry);
                } else {
                    self.head_stream_closed = true;
                    self.tail_stream.push_back(entry);
                }
            }
        }
        self.enforce_budget();
    }

    fn update_last_pinned_tail_eviction_counts(&mut self) {
        let Some(last) = self.pinned_tail.last_mut() else {
            return;
        };
        if last.event["type"] != "response_phase_summary" {
            return;
        }
        let Some(object) = last.event.as_object_mut() else {
            return;
        };
        if self.evicted_event_count > 0 || self.evicted_bytes > 0 {
            object.insert(
                "trace_evicted_event_count".to_string(),
                Value::from(self.evicted_event_count),
            );
            object.insert(
                "trace_evicted_bytes".to_string(),
                Value::from(self.evicted_bytes),
            );
        }
        let old_bytes = last.serialized_bytes;
        let new_bytes = serialized_event_bytes(&last.event);
        last.serialized_bytes = new_bytes;
        self.total_bytes = self
            .total_bytes
            .saturating_sub(old_bytes)
            .saturating_add(new_bytes);
        self.enforce_budget();
    }

    fn enforce_budget(&mut self) {
        while self.total_events() > PROVIDER_HTTP_FAILURE_TRACE_MAX_EVENTS {
            if let Some(evicted) = self.tail_stream.pop_front() {
                self.record_evicted_entry(evicted.serialized_bytes);
                continue;
            }
            if let Some(evicted) = self.head_stream.pop() {
                self.head_stream_bytes = self
                    .head_stream_bytes
                    .saturating_sub(evicted.serialized_bytes);
                self.head_stream_closed = true;
                self.record_evicted_entry(evicted.serialized_bytes);
                continue;
            }
            break;
        }

        while self.total_bytes > PROVIDER_HTTP_FAILURE_TRACE_MAX_BYTES {
            if self.compact_oversized_request_body(
                PROVIDER_HTTP_FAILURE_TRACE_MAX_REQUEST_BYTES_UNDER_PRESSURE,
            ) {
                continue;
            }
            if self.tail_stream.len() > 1 {
                if let Some(evicted) = self.tail_stream.pop_front() {
                    self.record_evicted_entry(evicted.serialized_bytes);
                    continue;
                }
            }
            if let Some(evicted) = self.head_stream.pop() {
                self.head_stream_bytes = self
                    .head_stream_bytes
                    .saturating_sub(evicted.serialized_bytes);
                self.head_stream_closed = true;
                self.record_evicted_entry(evicted.serialized_bytes);
                continue;
            }
            if self.tail_stream.len() == 1 {
                let remaining_budget =
                    PROVIDER_HTTP_FAILURE_TRACE_MAX_BYTES.saturating_sub(self.pinned_bytes());
                let Some(entry) = self.tail_stream.front_mut() else {
                    break;
                };
                if entry.serialized_bytes > remaining_budget {
                    let freed = compact_stream_event_to_budget(entry, remaining_budget);
                    if freed > 0 {
                        self.total_bytes = self.total_bytes.saturating_sub(freed);
                        self.evicted_bytes = self.evicted_bytes.saturating_add(freed as u64);
                    }
                    if entry.serialized_bytes <= remaining_budget {
                        continue;
                    }
                    if let Some(evicted) = self.tail_stream.pop_front() {
                        self.record_evicted_entry(evicted.serialized_bytes);
                        continue;
                    }
                }
            }
            if self.compact_oversized_request_body(0) {
                continue;
            }
            break;
        }
    }

    fn compact_oversized_request_body(&mut self, min_event_bytes: usize) -> bool {
        for entry in &mut self.pinned_head {
            if entry.serialized_bytes <= min_event_bytes {
                continue;
            }
            let freed = compact_request_event(entry);
            if freed > 0 {
                self.total_bytes = self.total_bytes.saturating_sub(freed);
                self.evicted_bytes = self.evicted_bytes.saturating_add(freed as u64);
                return true;
            }
        }
        false
    }

    fn record_evicted_entry(&mut self, bytes: usize) {
        self.total_bytes = self.total_bytes.saturating_sub(bytes);
        self.evicted_event_count = self.evicted_event_count.saturating_add(1);
        self.evicted_bytes = self.evicted_bytes.saturating_add(bytes as u64);
    }
}

fn classify_trace_event_retention(event: &Value) -> TraceEventRetention {
    match event["type"].as_str() {
        Some("request" | "timeout_policy" | "response_headers") => TraceEventRetention::PinnedHead,
        Some("stream_failure" | "response_phase_summary") => TraceEventRetention::PinnedTail,
        _ => TraceEventRetention::StreamWindow,
    }
}

fn serialized_event_bytes(event: &Value) -> usize {
    serde_json::to_vec(event)
        .map(|buf| buf.len().saturating_add(1))
        .unwrap_or(0)
}

fn serialized_map_bytes(object: &Map<String, Value>) -> usize {
    serde_json::to_vec(object)
        .map(|buf| buf.len().saturating_add(1))
        .unwrap_or(0)
}

fn compact_request_event(entry: &mut BufferedTraceEvent) -> usize {
    if entry.event["type"] != "request" {
        return 0;
    }
    let old_bytes = entry.serialized_bytes;
    let Some(object) = entry.event.as_object_mut() else {
        return 0;
    };
    let Some(body) = object.get("body") else {
        return 0;
    };
    if body.get("_truncated").and_then(Value::as_bool) == Some(true) {
        return 0;
    }
    let original_bytes = serde_json::to_vec(body).map(|buf| buf.len()).unwrap_or(0);
    object.insert(
        "body".to_string(),
        json!({
            "_truncated": true,
            "original_bytes": original_bytes,
            "reason": "failure_trace_payload_budget",
        }),
    );
    let new_bytes = serialized_map_bytes(object);
    entry.serialized_bytes = new_bytes;
    old_bytes.saturating_sub(new_bytes)
}

fn compact_stream_event_to_budget(entry: &mut BufferedTraceEvent, max_event_bytes: usize) -> usize {
    let old_bytes = entry.serialized_bytes;
    let Some(object) = entry.event.as_object_mut() else {
        return 0;
    };
    let field_name = if object.contains_key("text") {
        "text"
    } else if object.contains_key("body") {
        "body"
    } else {
        return 0;
    };
    match object.get(field_name) {
        Some(Value::String(raw)) => {
            let original_bytes = raw.len();
            let raw_owned = raw.clone();
            object.insert(field_name.to_string(), Value::String(String::new()));
            object.insert("truncated".to_string(), Value::Bool(true));
            object.insert(
                format!("original_{field_name}_bytes"),
                Value::from(original_bytes),
            );
            let overhead = serialized_map_bytes(object);
            if overhead >= max_event_bytes {
                entry.serialized_bytes = overhead;
                return old_bytes.saturating_sub(overhead);
            }
            let budget_for_content = max_event_bytes.saturating_sub(overhead);
            let mut snippet = tail_utf8_within_bytes(&raw_owned, budget_for_content);
            loop {
                object.insert(field_name.to_string(), Value::String(snippet.to_string()));
                let candidate_bytes = serialized_map_bytes(object);
                if candidate_bytes <= max_event_bytes || snippet.is_empty() {
                    entry.serialized_bytes = candidate_bytes;
                    return old_bytes.saturating_sub(candidate_bytes);
                }
                let excess = candidate_bytes.saturating_sub(max_event_bytes);
                let next_target = snippet.len().saturating_sub(excess.max(1));
                snippet = tail_utf8_within_bytes(&raw_owned, next_target);
            }
        }
        Some(other) => {
            if other.get("_truncated").and_then(Value::as_bool) == Some(true) {
                return 0;
            }
            let original_bytes = serde_json::to_vec(other).map(|buf| buf.len()).unwrap_or(0);
            object.insert(
                field_name.to_string(),
                json!({
                    "_truncated": true,
                    "original_bytes": original_bytes,
                    "reason": "failure_trace_payload_budget",
                }),
            );
            let new_bytes = serialized_map_bytes(object);
            entry.serialized_bytes = new_bytes;
            old_bytes.saturating_sub(new_bytes)
        }
        None => 0,
    }
}

fn tail_utf8_within_bytes(value: &str, max_bytes: usize) -> &str {
    if value.len() <= max_bytes {
        return value;
    }
    if max_bytes == 0 {
        return "";
    }
    let mut start = value.len() - max_bytes;
    while start < value.len() && !value.is_char_boundary(start) {
        start += 1;
    }
    &value[start..]
}

impl ProviderHttpTrace {
    #[cfg(any(test, feature = "runtime-tests"))]
    pub fn failure_only_for_tests(home_dir: impl Into<PathBuf>) -> Self {
        Self {
            home_dir: home_dir.into(),
            mode: ProviderHttpTraceMode::FailureOnly,
        }
    }

    #[cfg(test)]
    pub(crate) fn all_for_tests(home_dir: impl Into<PathBuf>) -> Self {
        Self {
            home_dir: home_dir.into(),
            mode: ProviderHttpTraceMode::All,
        }
    }

    pub fn from_env(home_dir: impl Into<PathBuf>) -> Option<Self> {
        let mode = if std::env::var(PROVIDER_HTTP_TRACE_ENV).ok().as_deref() == Some("1") {
            ProviderHttpTraceMode::All
        } else if std::env::var(PROVIDER_HTTP_FAILURE_TRACE_ENV)
            .ok()
            .as_deref()
            == Some("1")
        {
            ProviderHttpTraceMode::FailureOnly
        } else {
            return None;
        };
        Some(Self {
            home_dir: home_dir.into(),
            mode,
        })
    }

    pub fn begin_request(
        &self,
        agent_id: Option<&str>,
        provider: &str,
        model_ref: Option<&str>,
        url: &str,
        endpoint_kind: &str,
        headers: &[(&str, String)],
        body: &Value,
    ) -> Option<ProviderHttpTraceRequest> {
        let started_at = Instant::now();
        let agent_id = agent_id
            .filter(|value| !value.trim().is_empty())
            .map(ToString::to_string)
            .or_else(|| {
                std::env::var("HOLON_AGENT_ID")
                    .ok()
                    .filter(|value| !value.trim().is_empty())
            })
            .unwrap_or_else(|| "unknown-agent".into());
        let sequence = PROVIDER_HTTP_TRACE_SEQ.fetch_add(1, Ordering::Relaxed);
        let request = ProviderHttpTraceRequest {
            inner: Arc::new(Mutex::new(ProviderHttpTraceRequestState {
                home_dir: self.home_dir.clone(),
                mode: self.mode,
                agent_id,
                sequence,
                file_path: None,
                failure_buffer: FailureOnlyTraceBuffer::default(),
                stream_text_decoder: IncrementalUtf8LossyDecoder::new(),
                started_at,
                response_headers_at: None,
                first_body_chunk_at: None,
                last_progress_at: None,
                stream_body_bytes_received: 0,
                stream_chunk_count: 0,
                sse_event_count: None,
                body_read_completed_at: None,
                completed_body_bytes: None,
                timeout_policy: None,
            })),
        };
        request.write_event(json!({
            "type": "request",
            "created_at_ms": current_time_millis(),
            "sequence": sequence,
            "provider": provider,
            "model_ref": model_ref,
            "endpoint_kind": endpoint_kind,
            "url": redact_url(url),
            "headers": redact_headers(headers),
            "body": redact_json_secrets(body),
        }));
        Some(request)
    }
}

impl ProviderHttpTraceRequest {
    #[cfg(any(test, feature = "runtime-tests"))]
    pub fn buffered_events(&self) -> Vec<Value> {
        self.inner
            .lock()
            .unwrap()
            .failure_buffer
            .iter()
            .cloned()
            .collect()
    }

    pub fn write_timeout_policy(
        &self,
        connect: Duration,
        headers: Duration,
        body: Duration,
        idle: Duration,
        total: Option<Duration>,
    ) {
        let Ok(mut guard) = self.inner.lock() else {
            return;
        };
        let policy = json!({
            "connect_timeout_ms": connect.as_millis(),
            "response_headers_timeout_ms": headers.as_millis(),
            "response_body_timeout_ms": body.as_millis(),
            "stream_idle_timeout_ms": idle.as_millis(),
            "total_timeout_ms": total.map(|duration| duration.as_millis()),
        });
        guard.timeout_policy = Some(policy.clone());
        write_event(
            &mut guard,
            json!({
                "type": "timeout_policy",
                "created_at_ms": current_time_millis(),
                "policy": policy,
            }),
        );
    }

    pub fn write_response_headers(
        &self,
        status: reqwest::StatusCode,
        headers: &reqwest::header::HeaderMap,
    ) {
        let Ok(mut guard) = self.inner.lock() else {
            return;
        };
        let elapsed = guard.started_at.elapsed();
        guard.response_headers_at.get_or_insert(elapsed);
        guard.last_progress_at = Some(elapsed);
        write_event(
            &mut guard,
            json!({
                "type": "response_headers",
                "created_at_ms": current_time_millis(),
                "status": status.as_u16(),
                "headers": redact_header_map(headers),
            }),
        );
    }

    pub fn write_response_body(&self, body: &str) {
        let Ok(mut guard) = self.inner.lock() else {
            return;
        };
        let elapsed = guard.started_at.elapsed();
        guard.body_read_completed_at = Some(elapsed);
        guard.completed_body_bytes = Some(body.len());
        guard.last_progress_at = Some(elapsed);
        // A complete decoded body does not establish when its first byte arrived.
        write_event(
            &mut guard,
            json!({
                "type": "response_body",
                "created_at_ms": current_time_millis(),
                "bytes": body.len(),
                "body": body,
            }),
        );
    }

    pub fn begin_sse_stream(&self) {
        let Ok(mut guard) = self.inner.lock() else {
            return;
        };
        guard.sse_event_count.get_or_insert(0);
    }

    pub fn record_sse_event(&self) {
        let Ok(mut guard) = self.inner.lock() else {
            return;
        };
        let count = guard.sse_event_count.get_or_insert(0);
        *count = count.saturating_add(1);
    }

    pub fn write_stream_chunk(&self, chunk: &[u8]) {
        let Ok(mut guard) = self.inner.lock() else {
            return;
        };
        if !chunk.is_empty() {
            let elapsed = guard.started_at.elapsed();
            guard.first_body_chunk_at.get_or_insert(elapsed);
            guard.last_progress_at = Some(elapsed);
            guard.stream_body_bytes_received = guard
                .stream_body_bytes_received
                .saturating_add(chunk.len() as u64);
            guard.stream_chunk_count = guard.stream_chunk_count.saturating_add(1);
        }
        let text = guard.stream_text_decoder.push(chunk);
        write_event(
            &mut guard,
            json!({
                "type": "stream_chunk",
                "created_at_ms": current_time_millis(),
                "bytes": chunk.len(),
                "text": text,
            }),
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub fn write_stream_failure(
        &self,
        stage: &str,
        stream_read_error: ProviderStreamReadError,
        status: Option<u16>,
        stream_body_bytes_received: u64,
        stream_chunk_count: u64,
        sse_event_count: u64,
        reqwest: Option<&ReqwestTransportDiagnostics>,
        source_chain: &[String],
    ) {
        let Ok(mut guard) = self.inner.lock() else {
            return;
        };
        guard.sse_event_count = Some(sse_event_count);
        flush_stream_text(&mut guard);
        let mut event = Map::new();
        event.insert("type".into(), json!("stream_failure"));
        event.insert("created_at_ms".into(), json!(current_time_millis()));
        event.insert("stage".into(), json!(stage));
        event.insert("streaming".into(), json!(true));
        event.insert(
            "stream_read_error".into(),
            json!(stream_read_error.as_str()),
        );
        if let Some(status) = status {
            event.insert("status".into(), json!(status));
        }
        event.insert(
            "stream_body_bytes_received".into(),
            json!(stream_body_bytes_received),
        );
        event.insert("stream_chunk_count".into(), json!(stream_chunk_count));
        event.insert("sse_event_count".into(), json!(sse_event_count));
        if let Some(reqwest) = reqwest {
            if let Ok(value) = serde_json::to_value(reqwest) {
                event.insert("reqwest".into(), value);
            }
        }
        if !source_chain.is_empty() {
            event.insert("source_chain".into(), json!(source_chain));
        }
        write_event(&mut guard, Value::Object(event));
    }

    pub fn write_stream_terminal(&self, body: &Value) {
        let Ok(mut guard) = self.inner.lock() else {
            return;
        };
        flush_stream_text(&mut guard);
        write_event(
            &mut guard,
            json!({
                "type": "stream_terminal_response",
                "created_at_ms": current_time_millis(),
                "body": body,
            }),
        );
    }

    pub fn diagnostics(&self, status: Option<u16>) -> Option<ProviderHttpTraceDiagnostics> {
        let mut guard = self.inner.lock().ok()?;
        flush_stream_text(&mut guard);
        let elapsed = guard.started_at.elapsed();
        let phase = if guard.body_read_completed_at.is_some() {
            "body_complete"
        } else if guard.first_body_chunk_at.is_some() {
            "body_streaming"
        } else if guard.response_headers_at.is_some() {
            "response_headers"
        } else {
            "request_started"
        };
        let mut summary = Map::new();
        summary.insert("type".into(), json!("response_phase_summary"));
        summary.insert("created_at_ms".into(), json!(current_time_millis()));
        summary.insert("phase".into(), json!(phase));
        summary.insert("elapsed_ms".into(), json!(elapsed.as_millis()));
        summary.insert(
            "response_headers_elapsed_ms".into(),
            json!(guard.response_headers_at.map(|at| at.as_millis())),
        );
        summary.insert(
            "first_body_chunk_elapsed_ms".into(),
            json!(guard.first_body_chunk_at.map(|at| at.as_millis())),
        );
        summary.insert(
            "last_progress_elapsed_ms".into(),
            json!(guard.last_progress_at.map(|at| at.as_millis())),
        );
        summary.insert(
            "since_last_progress_ms".into(),
            json!(elapsed
                .saturating_sub(guard.last_progress_at.unwrap_or_default())
                .as_millis()),
        );
        summary.insert(
            "stream_body_bytes_received".into(),
            json!(guard.stream_body_bytes_received),
        );
        summary.insert("stream_chunk_count".into(), json!(guard.stream_chunk_count));
        if let Some(sse_event_count) = guard.sse_event_count {
            summary.insert("sse_event_count".into(), json!(sse_event_count));
        }
        summary.insert(
            "body_read_completed_elapsed_ms".into(),
            json!(guard.body_read_completed_at.map(|at| at.as_millis())),
        );
        summary.insert(
            "completed_body_bytes".into(),
            json!(guard.completed_body_bytes),
        );
        // Keep effective budgets even if their event fell out of the failure-only window.
        summary.insert("timeout_policy".into(), json!(guard.timeout_policy));
        if guard.failure_buffer.evicted_event_count > 0 || guard.failure_buffer.evicted_bytes > 0 {
            summary.insert(
                "trace_evicted_event_count".into(),
                json!(guard.failure_buffer.evicted_event_count),
            );
            summary.insert(
                "trace_evicted_bytes".into(),
                json!(guard.failure_buffer.evicted_bytes),
            );
        }
        write_event(&mut guard, Value::Object(summary));
        if guard.mode == ProviderHttpTraceMode::FailureOnly {
            guard
                .failure_buffer
                .update_last_pinned_tail_eviction_counts();
        }
        let path = ensure_trace_file(&mut guard)?;
        Some(ProviderHttpTraceDiagnostics {
            capture_id: format!("provider-http-{:016x}", guard.sequence),
            mode: guard.mode.as_str().to_string(),
            path: path.to_string_lossy().to_string(),
            status,
        })
    }

    fn write_event(&self, event: Value) {
        let Ok(mut guard) = self.inner.lock() else {
            return;
        };
        write_event(&mut guard, event);
    }
}

fn flush_stream_text(state: &mut ProviderHttpTraceRequestState) {
    let text = state.stream_text_decoder.finish();
    if text.is_empty() {
        return;
    }
    write_event(
        state,
        json!({
            "type": "stream_text_flush",
            "created_at_ms": current_time_millis(),
            "text": text,
        }),
    );
}

fn write_event(state: &mut ProviderHttpTraceRequestState, event: Value) {
    match state.mode {
        ProviderHttpTraceMode::All => {
            let Some(path) = ensure_trace_file(state) else {
                return;
            };
            append_trace_event(&path, &event);
        }
        ProviderHttpTraceMode::FailureOnly => {
            state.failure_buffer.push(event);
        }
    }
}

fn ensure_trace_file(state: &mut ProviderHttpTraceRequestState) -> Option<PathBuf> {
    if let Some(path) = &state.file_path {
        return Some(path.clone());
    }
    let trace_dir = state
        .home_dir
        .join(".holon")
        .join("http-trace")
        .join(sanitize_trace_path_segment(&state.agent_id));
    fs::create_dir_all(&trace_dir).ok()?;
    let created_at_ms = current_time_millis();
    let path = trace_dir.join(format!(
        "trace-{created_at_ms}-{sequence}.jsonl",
        sequence = state.sequence
    ));
    write_trace_events(&path, state.failure_buffer.iter()).ok()?;
    state.failure_buffer.clear();
    state.file_path = Some(path.clone());
    Some(path)
}

fn write_trace_events<'a>(path: &Path, events: impl Iterator<Item = &'a Value>) -> io::Result<()> {
    let mut file = File::create(path)?;
    for event in events {
        serde_json::to_writer(&mut file, event).map_err(io::Error::other)?;
        writeln!(file)?;
    }
    Ok(())
}

fn append_trace_event(path: &Path, event: &Value) {
    let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) else {
        return;
    };
    if serde_json::to_writer(&mut file, event).is_ok() {
        let _ = writeln!(file);
    }
}

pub fn sanitize_trace_path_segment(value: &str) -> String {
    value
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.') {
                ch
            } else {
                '_'
            }
        })
        .collect()
}

pub fn redact_headers(headers: &[(&str, String)]) -> Value {
    Value::Array(
        headers
            .iter()
            .map(|(name, value)| {
                json!({
                    "name": *name,
                    "value": redact_header_value(name, value),
                })
            })
            .collect(),
    )
}

fn redact_header_map(headers: &reqwest::header::HeaderMap) -> Value {
    Value::Array(
        headers
            .iter()
            .map(|(name, value)| {
                let value = value.to_str().unwrap_or("<non-utf8>");
                json!({
                    "name": name.as_str(),
                    "value": redact_header_value(name.as_str(), value),
                })
            })
            .collect(),
    )
}

fn redact_header_value(name: &str, value: &str) -> String {
    let lowered = name.to_ascii_lowercase();
    // Unknown headers may carry operator-configured values, regardless of name.
    // Only transport-owned protocol controls are safe to display.
    if !matches!(
        lowered.as_str(),
        "content-type"
            | "content-length"
            | "accept"
            | "anthropic-version"
            | "anthropic-beta"
            | "openai-beta"
    ) {
        "[REDACTED]".into()
    } else {
        value.into()
    }
}

pub fn redact_url(raw: &str) -> String {
    let Ok(mut url) = reqwest::Url::parse(raw) else {
        return raw.into();
    };
    if url.password().is_some() {
        let _ = url.set_password(Some("[REDACTED]"));
    }
    if !url.username().is_empty() {
        let _ = url.set_username("[REDACTED]");
    }
    let redacted_pairs = url
        .query_pairs()
        .map(|(key, value)| {
            let lowered = key.to_ascii_lowercase();
            let value = if lowered.contains("key")
                || lowered.contains("token")
                || lowered.contains("secret")
            {
                "[REDACTED]".into()
            } else {
                value.into_owned()
            };
            (key.into_owned(), value)
        })
        .collect::<Vec<_>>();
    if !redacted_pairs.is_empty() {
        url.query_pairs_mut().clear().extend_pairs(redacted_pairs);
    }
    url.to_string()
}

pub fn redact_json_secrets(value: &Value) -> Value {
    match value {
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(key, value)| {
                    let lowered = key.to_ascii_lowercase();
                    let value = if is_secret_json_key(&lowered) {
                        Value::String("[REDACTED]".into())
                    } else {
                        redact_json_secrets(value)
                    };
                    (key.clone(), value)
                })
                .collect(),
        ),
        Value::Array(items) => Value::Array(items.iter().map(redact_json_secrets).collect()),
        other => other.clone(),
    }
}

fn is_secret_json_key(lowered: &str) -> bool {
    lowered.contains("api_key")
        || lowered.contains("apikey")
        || lowered.contains("secret")
        || lowered == "authorization"
        || lowered == "token"
        || lowered.ends_with("_token")
        || lowered.starts_with("token_")
        || lowered.contains("_token_")
}

fn current_time_millis() -> u128 {
    SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map(|duration| duration.as_millis())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests;
