use super::{
    redact_headers, redact_json_secrets, redact_url, sanitize_trace_path_segment,
    ProviderHttpTrace, ProviderHttpTraceDiagnostics,
};
use serde_json::{json, Value};
use std::{fs, path::Path, time::Duration};

fn failure_trace_request(home: &Path) -> super::ProviderHttpTraceRequest {
    ProviderHttpTrace::failure_only_for_tests(home)
        .begin_request(
            Some("agent/one"),
            "openai",
            Some("openai/gpt-test"),
            "https://api.example.com/v1/responses",
            "responses",
            &[],
            &json!({}),
        )
        .unwrap()
}

fn failure_trace_events(request: &super::ProviderHttpTraceRequest) -> Vec<Value> {
    let diagnostics = request.diagnostics(Some(500)).unwrap();
    fs::read_to_string(diagnostics.path)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn phase_summary(events: &[Value]) -> &Value {
    events
        .iter()
        .find(|event| event["type"] == "response_phase_summary")
        .expect("phase summary should be recorded")
}

#[test]
fn provider_http_trace_records_effective_timeout_policy() {
    for total in [None, Some(Duration::from_secs(10))] {
        let home = tempfile::tempdir().unwrap();
        let request = failure_trace_request(home.path());
        request.write_timeout_policy(
            Duration::from_millis(250),
            Duration::from_secs(1),
            Duration::from_secs(2),
            Duration::from_secs(3),
            total,
        );
        assert!(!home.path().join(".holon/http-trace").exists());

        let events = failure_trace_events(&request);
        let policy = json!({
            "connect_timeout_ms": 250,
            "response_headers_timeout_ms": 1_000,
            "response_body_timeout_ms": 2_000,
            "stream_idle_timeout_ms": 3_000,
            "total_timeout_ms": total.map(|duration| duration.as_millis()),
        });
        assert_eq!(events[1]["type"], "timeout_policy");
        assert_eq!(events[1]["policy"], policy);
        assert_eq!(phase_summary(&events)["timeout_policy"], policy);
    }
}

#[test]
fn provider_http_failure_trace_summarizes_request_before_response() {
    let home = tempfile::tempdir().unwrap();
    let request = failure_trace_request(home.path());
    request.inner.lock().unwrap().started_at -= Duration::from_secs(2);

    let events = failure_trace_events(&request);
    let summary = phase_summary(&events);
    assert_eq!(summary["phase"], "request_started");
    assert!(summary["elapsed_ms"].as_u64().unwrap() >= 2_000);
    assert_eq!(summary["since_last_progress_ms"], summary["elapsed_ms"]);
    assert!(summary["response_headers_elapsed_ms"].is_null());
    assert!(summary["first_body_chunk_elapsed_ms"].is_null());
    assert!(summary["last_progress_elapsed_ms"].is_null());
    assert_eq!(summary["stream_body_bytes_received"], 0);
}

#[test]
fn provider_http_failure_trace_distinguishes_headers_without_body_progress() {
    let home = tempfile::tempdir().unwrap();
    let request = failure_trace_request(home.path());
    request.write_response_headers(reqwest::StatusCode::OK, &reqwest::header::HeaderMap::new());
    request.write_stream_chunk(&[]);
    {
        let mut state = request.inner.lock().unwrap();
        assert_eq!(state.last_progress_at, state.response_headers_at);
        state.started_at -= Duration::from_secs(2);
    }

    let events = failure_trace_events(&request);
    let summary = phase_summary(&events);
    assert_eq!(summary["phase"], "response_headers");
    assert!(summary["response_headers_elapsed_ms"].is_number());
    assert!(summary["first_body_chunk_elapsed_ms"].is_null());
    assert_eq!(summary["stream_body_bytes_received"], 0);
    assert!(summary["since_last_progress_ms"].as_u64().unwrap() >= 2_000);
    assert!(summary["body_read_completed_elapsed_ms"].is_null());
    assert!(summary["completed_body_bytes"].is_null());
}

#[test]
fn provider_http_failure_trace_counts_nonempty_chunks_before_utf8_is_complete() {
    let home = tempfile::tempdir().unwrap();
    let request = failure_trace_request(home.path());
    request.write_response_headers(reqwest::StatusCode::OK, &reqwest::header::HeaderMap::new());
    request.write_stream_chunk(&[0xF0, 0x9F]);
    let first_chunk_at = {
        let state = request.inner.lock().unwrap();
        assert!(state.first_body_chunk_at >= state.response_headers_at);
        assert_eq!(state.stream_body_bytes_received, 2);
        assert_eq!(state.first_body_chunk_at, state.last_progress_at);
        state.first_body_chunk_at.unwrap()
    };
    request.write_stream_chunk(&[]);
    assert_eq!(
        request.inner.lock().unwrap().last_progress_at,
        Some(first_chunk_at)
    );
    request.write_stream_chunk(&[0x98, 0x80]);
    {
        let mut state = request.inner.lock().unwrap();
        assert_eq!(state.first_body_chunk_at, Some(first_chunk_at));
        assert!(state.last_progress_at.unwrap() >= first_chunk_at);
        state.started_at -= Duration::from_secs(3);
    }

    let events = failure_trace_events(&request);
    let summary = phase_summary(&events);
    assert_eq!(summary["phase"], "body_streaming");
    assert_eq!(
        summary["first_body_chunk_elapsed_ms"],
        json!(first_chunk_at.as_millis())
    );
    assert_eq!(summary["stream_body_bytes_received"], 4);
    assert!(summary["since_last_progress_ms"].as_u64().unwrap() >= 3_000);
    assert!(summary["body_read_completed_elapsed_ms"].is_null());
}

#[test]
fn provider_http_trace_complete_body_does_not_invent_first_chunk_or_double_count() {
    for streamed in [false, true] {
        let home = tempfile::tempdir().unwrap();
        let request = failure_trace_request(home.path());
        let body = "hello😀";
        if streamed {
            request.write_stream_chunk(body.as_bytes());
        }
        request.write_response_body(body);

        let events = failure_trace_events(&request);
        let summary = phase_summary(&events);
        assert_eq!(summary["phase"], "body_complete");
        assert_eq!(summary["first_body_chunk_elapsed_ms"].is_number(), streamed);
        assert_eq!(
            summary["stream_body_bytes_received"],
            json!(if streamed { body.len() } else { 0 })
        );
        assert_eq!(summary["completed_body_bytes"], json!(body.len()));
        assert_eq!(
            summary["last_progress_elapsed_ms"],
            summary["body_read_completed_elapsed_ms"]
        );
    }
}

#[test]
fn provider_http_failure_trace_summary_survives_event_window_eviction() {
    let home = tempfile::tempdir().unwrap();
    let request = failure_trace_request(home.path());
    request.write_timeout_policy(
        Duration::from_secs(1),
        Duration::from_secs(2),
        Duration::from_secs(3),
        Duration::from_secs(4),
        Some(Duration::from_secs(30)),
    );
    request.write_response_headers(reqwest::StatusCode::OK, &reqwest::header::HeaderMap::new());
    let chunk_count = super::PROVIDER_HTTP_FAILURE_TRACE_MAX_EVENTS + 10;
    for _ in 0..chunk_count {
        request.write_stream_chunk(b"x");
    }
    assert!(!home.path().join(".holon/http-trace").exists());

    let events = failure_trace_events(&request);
    assert_eq!(events.len(), super::PROVIDER_HTTP_FAILURE_TRACE_MAX_EVENTS);
    assert_eq!(events[0]["type"], "request");
    assert_eq!(events[1]["type"], "timeout_policy");
    assert_eq!(events[2]["type"], "response_headers");
    assert_eq!(events.last().unwrap()["type"], "response_phase_summary");
    let summary = phase_summary(&events);
    assert_eq!(summary["phase"], "body_streaming");
    assert!(summary["response_headers_elapsed_ms"].is_number());
    assert!(summary["first_body_chunk_elapsed_ms"].is_number());
    assert_eq!(summary["stream_body_bytes_received"], json!(chunk_count));
    assert_eq!(summary["stream_chunk_count"], json!(chunk_count));
    assert_eq!(summary["timeout_policy"]["total_timeout_ms"], 30_000);
    assert!(summary["trace_evicted_event_count"].as_u64().unwrap() > 0);
}

#[test]
fn provider_http_trace_diagnostics_deserialize_without_capture_id() {
    let diagnostics: ProviderHttpTraceDiagnostics = serde_json::from_value(json!({
        "mode": "failure_only",
        "path": "/tmp/provider-http-trace.jsonl"
    }))
    .unwrap();

    assert_eq!(diagnostics.capture_id, "");
}

#[test]
fn provider_http_trace_redacts_secrets() {
    let headers = redact_headers(&[
        ("authorization", "Bearer secret".into()),
        ("openai-beta", "responses=experimental".into()),
        ("user-agent", "private-custom-value".into()),
        ("x-ordinary-routing", "arbitrary-secret-like-value".into()),
        ("x-goog-api-key", "gemini-secret".into()),
        ("x-opencode-session", "opaque-session".into()),
    ]);
    assert_eq!(headers[0]["value"], "[REDACTED]");
    assert_eq!(headers[1]["value"], "responses=experimental");
    for header in headers.as_array().unwrap().iter().skip(2) {
        assert_eq!(header["value"], "[REDACTED]");
    }

    assert_eq!(
            redact_url("https://user:pass@example.com/v1/responses?api_key=secret&debug=1"),
            "https://%5BREDACTED%5D:%5BREDACTED%5D@example.com/v1/responses?api_key=%5BREDACTED%5D&debug=1"
        );

    let body = redact_json_secrets(&json!({
        "model": "gpt-test",
        "max_output_tokens": 4096,
        "access_token": "secret",
        "nested": {
            "api_key": "secret",
            "prompt_tokens": 123,
            "reasoning_tokens": 45
        }
    }));
    assert_eq!(body["access_token"], "[REDACTED]");
    assert_eq!(body["nested"]["api_key"], "[REDACTED]");
    assert_eq!(body["max_output_tokens"], 4096);
    assert_eq!(body["nested"]["prompt_tokens"], 123);
    assert_eq!(body["nested"]["reasoning_tokens"], 45);
    assert_eq!(body["model"], "gpt-test");
}

#[test]
fn provider_http_trace_sanitizes_agent_path_segment() {
    assert_eq!(
        sanitize_trace_path_segment("agent/with spaces"),
        "agent_with_spaces"
    );
}

#[test]
fn provider_http_trace_writes_full_request_body_under_home() {
    let home = tempfile::tempdir().unwrap();
    let trace = ProviderHttpTrace {
        home_dir: home.path().to_path_buf(),
        mode: super::ProviderHttpTraceMode::All,
    };
    let body = json!({
        "model": "gpt-test",
        "input": [{ "type": "message", "content": "hello" }],
        "tools": [{ "type": "function", "name": "ApplyPatch" }]
    });

    trace
        .begin_request(
            Some("agent/one"),
            "openai",
            Some("openai/gpt-test"),
            "https://api.openai.com/v1/responses",
            "responses",
            &[("authorization", "Bearer secret".into())],
            &body,
        )
        .expect("trace should be written");

    let trace_dir = home.path().join(".holon/http-trace/agent_one");
    let entries = fs::read_dir(trace_dir)
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(entries.len(), 1);
    let line = fs::read_to_string(entries[0].path()).unwrap();
    let event: Value = serde_json::from_str(line.trim()).unwrap();
    assert_eq!(event["type"], "request");
    assert_eq!(
        event["body"]["tools"][0]["name"],
        Value::String("ApplyPatch".into())
    );
    assert_eq!(event["headers"][0]["value"], "[REDACTED]");
}

#[test]
fn provider_http_failure_trace_flushes_only_on_diagnostics() {
    for (case, status) in [("http_status", Some(400)), ("protocol_body", None)] {
        let home = tempfile::tempdir().unwrap_or_else(|error| panic!("case={case}: {error}"));
        let trace = ProviderHttpTrace {
            home_dir: home.path().to_path_buf(),
            mode: super::ProviderHttpTraceMode::FailureOnly,
        };
        let request = trace
            .begin_request(
                Some("agent/one"),
                "anthropic",
                Some("anthropic/mimo"),
                "https://api.example.com/v1/messages",
                "messages",
                &[("authorization", "Bearer secret".into())],
                &json!({"model": "mimo", "messages": [], "tools": [{"name": "ExecCommand"}]}),
            )
            .unwrap_or_else(|| panic!("case={case}: trace should be created"));
        if status.is_none() {
            request.write_response_body(
                r#"{"content":[{"type":"text","text":"<tool_call><function=ExecCommand>{}</function></tool_call>"}],"stop_reason":"tool_use"}"#,
            );
        }
        assert!(
            !home.path().join(".holon/http-trace/agent_one").exists(),
            "case={case}: trace opened before diagnostics"
        );

        let diagnostics = request
            .diagnostics(status)
            .unwrap_or_else(|| panic!("case={case}: diagnostics should write trace"));
        assert_eq!(diagnostics.mode, "failure_only", "case={case}");
        let text = fs::read_to_string(diagnostics.path)
            .unwrap_or_else(|error| panic!("case={case}: read trace: {error}"));
        for evidence in [
            r#""type":"request""#,
            r#""name":"ExecCommand""#,
            "[REDACTED]",
        ] {
            assert!(text.contains(evidence), "case={case}: missing {evidence}");
        }
        assert_eq!(
            text.contains(r#""type":"response_body""#),
            status.is_none(),
            "case={case}"
        );
        assert!(
            !text.contains("Bearer secret"),
            "case={case}: leaked authorization"
        );
    }
}

#[test]
fn provider_http_trace_preserves_utf8_across_stream_chunks() {
    let home = tempfile::tempdir().unwrap();
    let trace = ProviderHttpTrace {
        home_dir: home.path().to_path_buf(),
        mode: super::ProviderHttpTraceMode::All,
    };
    let request = trace
        .begin_request(
            Some("agent/one"),
            "openai",
            Some("openai/gpt-test"),
            "https://api.example.com/v1/responses",
            "responses",
            &[],
            &json!({}),
        )
        .unwrap();

    for byte in "😀".as_bytes() {
        request.write_stream_chunk(std::slice::from_ref(byte));
    }
    request.write_stream_terminal(&json!({ "status": "completed" }));

    let trace_dir = home.path().join(".holon/http-trace/agent_one");
    let path = fs::read_dir(trace_dir)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let events = fs::read_to_string(path)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect::<Vec<_>>();
    let text = events
        .iter()
        .filter_map(|event| {
            matches!(
                event["type"].as_str(),
                Some("stream_chunk" | "stream_text_flush")
            )
            .then(|| event["text"].as_str().unwrap_or_default())
        })
        .collect::<String>();

    assert_eq!(text, "😀");
    assert!(!text.contains('\u{FFFD}'));
}

#[test]
fn provider_http_failure_trace_flushes_incomplete_utf8_lossily() {
    let home = tempfile::tempdir().unwrap();
    let trace = ProviderHttpTrace {
        home_dir: home.path().to_path_buf(),
        mode: super::ProviderHttpTraceMode::FailureOnly,
    };
    let request = trace
        .begin_request(
            Some("agent/one"),
            "openai",
            Some("openai/gpt-test"),
            "https://api.example.com/v1/responses",
            "responses",
            &[],
            &json!({}),
        )
        .unwrap();
    request.write_stream_chunk(&[0xF0, 0x9F]);

    let diagnostics = request.diagnostics(Some(500)).unwrap();
    let trace_text = fs::read_to_string(diagnostics.path).unwrap();
    assert!(trace_text.contains("\"type\":\"stream_text_flush\""));
    assert!(trace_text.contains('�'));
}

#[test]
fn provider_http_failure_trace_keeps_buffer_when_trace_file_cannot_be_created() {
    let home = tempfile::tempdir().unwrap();
    let home_file = home.path().join("not-a-directory");
    fs::write(&home_file, "occupied").unwrap();
    let trace = ProviderHttpTrace {
        home_dir: home_file,
        mode: super::ProviderHttpTraceMode::FailureOnly,
    };
    let request = trace
        .begin_request(
            Some("agent/one"),
            "anthropic",
            Some("anthropic/claude"),
            "https://api.anthropic.com/v1/messages",
            "messages",
            &[("authorization", "Bearer secret".into())],
            &json!({ "model": "claude", "messages": [] }),
        )
        .expect("trace should be created");

    assert!(request.diagnostics(Some(500)).is_none());
    let events = request.buffered_events();
    assert_eq!(events.len(), 2);
    assert_eq!(events.first().unwrap()["type"], "request");
    assert_eq!(events.last().unwrap()["type"], "response_phase_summary");
    let state = request.inner.lock().unwrap();
    assert!(state.file_path.is_none());
}

#[test]
fn provider_http_failure_trace_keeps_head_and_recent_tail_within_event_budget() {
    let home = tempfile::tempdir().unwrap();
    let trace = ProviderHttpTrace {
        home_dir: home.path().to_path_buf(),
        mode: super::ProviderHttpTraceMode::FailureOnly,
    };
    let request = trace
        .begin_request(
            Some("agent/one"),
            "anthropic",
            Some("anthropic/claude"),
            "https://api.anthropic.com/v1/messages",
            "messages",
            &[("authorization", "Bearer secret".into())],
            &json!({ "model": "claude", "messages": [] }),
        )
        .expect("trace should be created");

    let total = super::PROVIDER_HTTP_FAILURE_TRACE_MAX_EVENTS + 20;
    for index in 0..total {
        request.write_stream_terminal(&json!({ "index": index }));
    }

    let events = request.buffered_events();
    assert_eq!(events.len(), super::PROVIDER_HTTP_FAILURE_TRACE_MAX_EVENTS);
    assert_eq!(events[0]["type"], "request");
    assert_eq!(events[1]["body"]["index"], 0);
    assert_eq!(events.last().unwrap()["body"]["index"], total - 1);
}

#[test]
fn provider_http_failure_trace_retains_both_ends_and_evicts_middle_chunks_under_event_budget() {
    let home = tempfile::tempdir().unwrap();
    let request = ProviderHttpTrace::failure_only_for_tests(home.path())
        .begin_request(
            Some("agent/stream"),
            "openai-codex",
            Some("openai-codex/gpt-5.4"),
            "https://user:pass@api.example.com/v1/responses?api_key=top-secret",
            "responses_streaming",
            &[
                ("authorization", "Bearer super-secret-token".into()),
                ("content-type", "application/json".into()),
            ],
            &json!({ "model": "gpt-5.4", "access_token": "body-secret" }),
        )
        .unwrap();
    request.write_timeout_policy(
        Duration::from_secs(1),
        Duration::from_secs(2),
        Duration::from_secs(3),
        Duration::from_secs(4),
        Some(Duration::from_secs(30)),
    );
    let mut response_headers = reqwest::header::HeaderMap::new();
    response_headers.insert(
        reqwest::header::CONTENT_TYPE,
        reqwest::header::HeaderValue::from_static("text/event-stream"),
    );
    response_headers.insert(
        reqwest::header::HeaderName::from_static("x-upstream-secret"),
        reqwest::header::HeaderValue::from_static("resp-secret-value"),
    );
    request.write_response_headers(reqwest::StatusCode::OK, &response_headers);
    request.begin_sse_stream();

    let total_chunks = 320usize;
    let mut total_bytes = 0u64;
    for index in 0..total_chunks {
        let payload = format!("data: {{\"seq\":{index:03}}}\n\n");
        total_bytes += payload.len() as u64;
        request.write_stream_chunk(payload.as_bytes());
        request.record_sse_event();
    }
    request.write_stream_failure(
        "streaming_response_body",
        crate::provider::ProviderStreamReadError::ChunkRead,
        Some(200),
        total_bytes,
        total_chunks as u64,
        total_chunks as u64,
        Some(&crate::provider::ReqwestTransportDiagnostics {
            is_timeout: false,
            is_connect: false,
            is_request: false,
            is_body: true,
            is_decode: true,
            is_redirect: false,
            status: None,
        }),
        &[
            "error decoding response body".into(),
            "unexpected EOF during chunk size line".into(),
        ],
    );

    let diagnostics = request.diagnostics(Some(200)).unwrap();
    let raw = fs::read_to_string(&diagnostics.path).unwrap();
    assert!(
        raw.len() <= super::PROVIDER_HTTP_FAILURE_TRACE_MAX_BYTES,
        "serialized payload {} exceeded 256 KiB",
        raw.len()
    );
    for secret in [
        "top-secret",
        "super-secret-token",
        "body-secret",
        "resp-secret-value",
        "user:pass",
    ] {
        assert!(!raw.contains(secret), "trace leaked secret {secret}");
    }

    let events: Vec<Value> = raw
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(events.len(), super::PROVIDER_HTTP_FAILURE_TRACE_MAX_EVENTS);
    assert_eq!(events[0]["type"], "request");
    assert_eq!(events[1]["type"], "timeout_policy");
    assert_eq!(events[2]["type"], "response_headers");
    assert_eq!(events[2]["status"], 200);
    assert_eq!(events[3]["type"], "stream_chunk");
    assert!(events[3]["text"].as_str().unwrap().contains("\"seq\":000"));

    // Middle chunks were evicted while the tail window immediately before failure survives.
    let retained_chunk_texts: Vec<&str> = events
        .iter()
        .filter(|event| event["type"] == "stream_chunk")
        .filter_map(|event| event["text"].as_str())
        .collect();
    assert!(
        !retained_chunk_texts
            .iter()
            .any(|text| text.contains("\"seq\":050")),
        "middle chunk should be evicted first"
    );
    assert!(
        retained_chunk_texts
            .iter()
            .any(|text| text.contains("\"seq\":319")),
        "final chunk before failure must be retained"
    );
    assert!(
        retained_chunk_texts
            .iter()
            .any(|text| text.contains("\"seq\":318")),
        "recent tail window before failure must be retained"
    );

    let failure = events
        .iter()
        .find(|event| event["type"] == "stream_failure")
        .expect("stream_failure marker must be retained");
    assert_eq!(failure["streaming"], true);
    assert_eq!(failure["stage"], "streaming_response_body");
    assert_eq!(failure["stream_read_error"], "chunk_read");
    assert_eq!(failure["status"], 200);
    assert_eq!(failure["stream_body_bytes_received"], json!(total_bytes));
    assert_eq!(failure["stream_chunk_count"], json!(total_chunks));
    assert_eq!(failure["sse_event_count"], json!(total_chunks));
    assert_eq!(failure["reqwest"]["is_decode"], true);
    assert_eq!(
        failure["source_chain"],
        json!([
            "error decoding response body",
            "unexpected EOF during chunk size line"
        ])
    );

    let summary = phase_summary(&events);
    assert_eq!(events.last().unwrap()["type"], "response_phase_summary");
    assert_eq!(summary["stream_body_bytes_received"], json!(total_bytes));
    assert_eq!(summary["stream_chunk_count"], json!(total_chunks));
    assert_eq!(summary["sse_event_count"], json!(total_chunks));
    assert!(summary["trace_evicted_event_count"].as_u64().unwrap() > 0);
}

#[test]
fn provider_http_failure_trace_enforces_256_kib_payload_budget_and_preserves_critical_evidence() {
    // Case A: fewer than 256 events, but total serialized bytes exceed 256 KiB.
    {
        let home = tempfile::tempdir().unwrap();
        let request = failure_trace_request(home.path());
        request.write_timeout_policy(
            Duration::from_secs(1),
            Duration::from_secs(2),
            Duration::from_secs(3),
            Duration::from_secs(4),
            None,
        );
        request.write_response_headers(reqwest::StatusCode::OK, &reqwest::header::HeaderMap::new());
        request.begin_sse_stream();

        for index in 0..80usize {
            let chunk = format!("chunk-{index:03}-{}", "a".repeat(8 * 1024));
            request.write_stream_chunk(chunk.as_bytes());
        }
        request.write_stream_failure(
            "streaming_response_body",
            crate::provider::ProviderStreamReadError::IdleTimeout,
            Some(200),
            80 * (8 * 1024 + 10),
            80,
            0,
            None,
            &["timed out waiting for SSE chunk".into()],
        );

        let diagnostics = request.diagnostics(Some(200)).unwrap();
        let raw = fs::read_to_string(&diagnostics.path).unwrap();
        assert!(raw.len() <= super::PROVIDER_HTTP_FAILURE_TRACE_MAX_BYTES);
        let events: Vec<Value> = raw
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert!(events.len() <= super::PROVIDER_HTTP_FAILURE_TRACE_MAX_EVENTS);
        assert_eq!(events[0]["type"], "request");
        assert_eq!(events[1]["type"], "timeout_policy");
        assert_eq!(events[2]["type"], "response_headers");
        assert!(raw.contains("chunk-000-"));
        assert!(!raw.contains("chunk-020-"));
        assert!(raw.contains("chunk-079-"));
        assert!(events.iter().any(|event| event["type"] == "stream_failure"));
        assert_eq!(events.last().unwrap()["type"], "response_phase_summary");
        assert_eq!(phase_summary(&events)["sse_event_count"], 0);
    }

    // Case B: oversized request body (> 256 KiB) compacts body while keeping headers + tail + failure.
    {
        let home = tempfile::tempdir().unwrap();
        let request = ProviderHttpTrace::failure_only_for_tests(home.path())
            .begin_request(
                Some("agent/big-req"),
                "openai-codex",
                Some("openai-codex/gpt-5.4"),
                "https://api.example.com/v1/responses",
                "responses_streaming",
                &[
                    ("authorization", "Bearer must-stay-redacted".into()),
                    ("content-type", "application/json".into()),
                ],
                &json!({
                    "model": "gpt-5.4",
                    "prompt": "p".repeat(300 * 1024),
                    "api_key": "must-not-leak"
                }),
            )
            .unwrap();
        request.write_response_headers(reqwest::StatusCode::OK, &reqwest::header::HeaderMap::new());
        request.write_stream_chunk(b"tail-evidence-before-disconnect");
        request.write_stream_failure(
            "streaming_response_body",
            crate::provider::ProviderStreamReadError::ChunkRead,
            Some(200),
            31,
            1,
            0,
            None,
            &["error decoding response body".into()],
        );

        let diagnostics = request.diagnostics(Some(200)).unwrap();
        let raw = fs::read_to_string(&diagnostics.path).unwrap();
        assert!(raw.len() <= super::PROVIDER_HTTP_FAILURE_TRACE_MAX_BYTES);
        assert!(!raw.contains("must-stay-redacted"));
        assert!(!raw.contains("must-not-leak"));
        let events: Vec<Value> = raw
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(events[0]["type"], "request");
        assert_eq!(events[0]["headers"][0]["value"], "[REDACTED]");
        assert_eq!(events[0]["headers"][1]["value"], "application/json");
        assert_eq!(events[0]["body"]["_truncated"], true);
        assert!(raw.contains("tail-evidence-before-disconnect"));
        assert!(events.iter().any(|event| event["type"] == "stream_failure"));
        assert_eq!(events.last().unwrap()["type"], "response_phase_summary");
    }

    // Case C: single oversized UTF-8 stream chunk (> 256 KiB) compacts safely on char boundary.
    {
        let home = tempfile::tempdir().unwrap();
        let request = failure_trace_request(home.path());
        request.write_response_headers(reqwest::StatusCode::OK, &reqwest::header::HeaderMap::new());
        let giant_utf8 = format!("{}TAIL😀END", "你".repeat(110 * 1024));
        request.write_stream_chunk(giant_utf8.as_bytes());
        request.write_stream_failure(
            "streaming_response_body",
            crate::provider::ProviderStreamReadError::ChunkRead,
            Some(200),
            giant_utf8.len() as u64,
            1,
            0,
            None,
            &["unexpected EOF".into()],
        );

        let diagnostics = request.diagnostics(Some(200)).unwrap();
        let raw = fs::read_to_string(&diagnostics.path).unwrap();
        assert!(raw.len() <= super::PROVIDER_HTTP_FAILURE_TRACE_MAX_BYTES);
        assert!(raw.contains("TAIL😀END"));
        let events: Vec<Value> = raw
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(events[0]["type"], "request");
        assert_eq!(events[1]["type"], "response_headers");
        assert!(events.iter().any(|event| event["type"] == "stream_failure"));
        assert_eq!(events.last().unwrap()["type"], "response_phase_summary");
    }
}

#[test]
fn provider_http_failure_trace_write_failure_with_stream_failure_is_isolated() {
    let home = tempfile::tempdir().unwrap();
    let occupied = home.path().join("occupied-file");
    fs::write(&occupied, "not a dir").unwrap();
    let request = ProviderHttpTrace::failure_only_for_tests(&occupied)
        .begin_request(
            Some("agent/one"),
            "openai-codex",
            Some("openai-codex/gpt-5.4"),
            "https://api.example.com/v1/responses",
            "responses_streaming",
            &[],
            &json!({}),
        )
        .unwrap();
    request.write_stream_chunk(b"data: {}\n\n");
    request.write_stream_failure(
        "streaming_response_body",
        crate::provider::ProviderStreamReadError::ChunkRead,
        Some(200),
        10,
        1,
        1,
        None,
        &["unexpected EOF".into()],
    );

    assert!(request.diagnostics(Some(200)).is_none());
    let buffered = request.buffered_events();
    assert!(buffered
        .iter()
        .any(|event| event["type"] == "stream_failure"));
    assert_eq!(buffered.last().unwrap()["type"], "response_phase_summary");
}
