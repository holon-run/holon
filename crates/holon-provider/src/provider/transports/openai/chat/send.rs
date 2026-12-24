use super::super::*;
use super::parse::parse_chat_completion_response;
#[cfg(any(test, feature = "runtime-tests"))]
use super::parse::{
    accumulate_chat_completion_stream_events, parse_buffered_chat_completion_response,
    process_chat_completion_sse_event, ChatCompletionSseEvent,
};
#[cfg(any(test, feature = "runtime-tests"))]
use crate::openai_chat::complete_chat_request;
use crate::openai_chat::{
    classify_error, ChatCompletionTarget, ChatCompletionsTransport, ChatFailureKind,
};
use chrono::DateTime;
use reqwest::{Body, RequestBuilder};

#[cfg(any(test, feature = "runtime-tests"))]
pub async fn send_chat_completion_request(
    client: &Client,
    url: String,
    body: Value,
    headers: Vec<(&str, String)>,
    timeouts: HttpTimeouts,
    trace: Option<&ProviderHttpTrace>,
    agent_id: Option<&str>,
    dispatch_guard: Option<&dyn ProviderDispatchGuard>,
) -> Result<ParsedOpenAiResponse> {
    let transport = RuntimeChatTransport {
        timeouts,
        trace,
        agent_id,
        dispatch_guard,
    };
    transport.settle(complete_chat_request(client, &url, body, headers, &transport).await)
}

pub async fn send_chat_completion_request_with_provider(
    provider: &ChatProvider,
    client: &Client,
    body: Value,
    headers: Vec<(&str, String)>,
    timeouts: HttpTimeouts,
    trace: Option<&ProviderHttpTrace>,
    agent_id: Option<&str>,
    dispatch_guard: Option<&dyn ProviderDispatchGuard>,
) -> Result<ParsedOpenAiResponse> {
    let transport = RuntimeChatTransport {
        timeouts,
        trace,
        agent_id,
        dispatch_guard,
    };
    transport.settle(
        provider
            .complete_with_client(client, body, headers, &transport)
            .await,
    )
}

struct RuntimeChatTransport<'a> {
    timeouts: HttpTimeouts,
    trace: Option<&'a ProviderHttpTrace>,
    agent_id: Option<&'a str>,
    dispatch_guard: Option<&'a dyn ProviderDispatchGuard>,
}

impl RuntimeChatTransport<'_> {
    fn settle(&self, result: Result<ParsedOpenAiResponse>) -> Result<ParsedOpenAiResponse> {
        if let Some(guard) = self.dispatch_guard {
            guard.after_request(result.as_ref().map(|parsed| Some(&parsed.response)))?;
        }
        result
    }
}

#[async_trait]
impl ChatCompletionsTransport for RuntimeChatTransport<'_> {
    type Trace = Option<ProviderHttpTraceRequest>;
    type Output = ParsedOpenAiResponse;

    fn begin_request(
        &self,
        target: &ChatCompletionTarget<'_>,
        headers: &[(&str, String)],
        body: &Value,
    ) -> Result<Self::Trace> {
        Ok(self.trace.and_then(|trace| {
            trace.begin_request(
                self.agent_id,
                "openai",
                Some(target.model_ref),
                target.url,
                "chat_completions",
                headers,
                body,
            )
        }))
    }

    fn request_body(&self, body: &Value) -> Result<Body> {
        Ok(serde_json::to_vec(body)?.into())
    }

    async fn send(
        &self,
        request: RequestBuilder,
        target: &ChatCompletionTarget<'_>,
        trace: &Self::Trace,
        request_started_at: DateTime<Utc>,
    ) -> Result<Self::Output> {
        let request_trace = trace.as_ref();
        let response = send_openai_request(
            request,
            "OpenAI Chat Completions request failed",
            "request_send",
            "openai",
            Some(target.model_ref),
            Some(target.url),
            RequestDeadline::FullRequest,
            self.timeouts,
            request_trace,
            self.dispatch_guard,
        )
        .await?;
        let response_headers_at = chrono::Utc::now();
        trace_response_headers(request_trace, response.status(), response.headers());
        let provider_request_id = provider_request_id_from_headers(response.headers());

        if !response.status().is_success() {
            let status = response.status();
            let retry_after = parse_retry_after(response.headers());
            let body = read_error_response_body(response, self.timeouts, request_trace).await?;
            return Err(classify_chat_completion_status_error(
                "OpenAI Chat Completions request failed",
                status,
                body,
                Some(target.model_ref),
                Some(target.url),
                request_trace,
                retry_after,
                false,
            ));
        }

        let body = match tokio::time::timeout(self.timeouts.body, response.text()).await {
            Ok(Ok(text)) => text,
            Ok(Err(error)) => {
                return Err(classify_reqwest_transport_error_with_trace(
                    "OpenAI Chat Completions response body failed",
                    "response_body",
                    "openai",
                    Some(target.model_ref),
                    Some(target.url),
                    error,
                    request_trace,
                ));
            }
            Err(_elapsed) => {
                return Err(timeout_transport_error_with_trace(
                    "OpenAI Chat Completions response body read timed out",
                    "response_body",
                    "openai",
                    Some(target.model_ref),
                    Some(target.url),
                    format!("timed out after {:?}", self.timeouts.body),
                    request_trace,
                ));
            }
        };
        let response_body_completed_at = chrono::Utc::now();

        let parsed: Value = serde_json::from_str(&body).map_err(|error| {
            trace_response_body(request_trace, &body);
            invalid_response_error("invalid OpenAI Chat Completions JSON", error)
        })?;

        let ended_at_length = parsed["choices"][0]["finish_reason"].as_str() == Some("length");
        let result = parse_chat_completion_response(parsed);
        // A length-limited response that fails decoding may contain partial
        // tool arguments, even when another error takes precedence over EOF.
        if !ended_at_length || result.is_ok() {
            trace_response_body(request_trace, &body);
        }
        let parsed = result?;
        let parse_completed_at = chrono::Utc::now();
        Ok(parsed
            .with_provider_request_id(provider_request_id)
            .with_transport_timeline(ProviderTransportTimeline {
                request_started_at,
                response_headers_at,
                response_body_completed_at: Some(response_body_completed_at),
                parse_completed_at,
                streaming: false,
            }))
    }
}

fn classify_chat_completion_status_error(
    context: &str,
    status: reqwest::StatusCode,
    body: String,
    model_ref: Option<&str>,
    url: Option<&str>,
    trace: Option<&ProviderHttpTraceRequest>,
    retry_after: Option<crate::provider::retry::ProviderRetryAfter>,
    streaming: bool,
) -> anyhow::Error {
    // Try to parse as OpenAI error response
    if let Ok(error_json) = serde_json::from_str::<Value>(&body) {
        if let Some(error_obj) = error_json.get("error") {
            return classify_openai_chat_completion_error_with_streaming(
                context,
                error_obj,
                status,
                model_ref,
                url,
                trace,
                retry_after,
                streaming,
            );
        }
    }

    // Fallback to generic status error classification
    crate::provider::retry::set_provider_transport_streaming(
        classify_status_error_with_trace(
            context,
            "response_status",
            Some("openai"),
            model_ref,
            url,
            status,
            body,
            trace,
            retry_after,
        ),
        streaming,
    )
}

#[cfg(any(test, feature = "runtime-tests"))]
pub fn classify_openai_chat_completion_error(
    context: &str,
    error: &Value,
    status: reqwest::StatusCode,
    model_ref: Option<&str>,
    url: Option<&str>,
    trace: Option<&ProviderHttpTraceRequest>,
    retry_after: Option<std::time::Duration>,
) -> anyhow::Error {
    classify_openai_chat_completion_error_with_streaming(
        context,
        error,
        status,
        model_ref,
        url,
        trace,
        retry_after.and_then(crate::provider::retry::ProviderRetryAfter::from_delay),
        false,
    )
}

fn classify_openai_chat_completion_error_with_streaming(
    context: &str,
    error: &Value,
    status: reqwest::StatusCode,
    model_ref: Option<&str>,
    url: Option<&str>,
    trace: Option<&ProviderHttpTraceRequest>,
    retry_after: Option<crate::provider::retry::ProviderRetryAfter>,
    streaming: bool,
) -> anyhow::Error {
    let detail = extract_upstream_error_detail_from_value(error);
    let error_type = detail
        .as_ref()
        .and_then(|detail| detail.error_type.as_deref())
        .unwrap_or("unknown");
    let error_message = detail
        .as_ref()
        .and_then(|detail| detail.message.as_deref())
        .unwrap_or("unknown error");
    let error_code = detail.as_ref().and_then(|detail| detail.code.as_deref());
    let canonical_code = crate::provider::retry::canonical_context_length_status_code(
        status,
        detail.as_ref(),
        error.as_str(),
    );
    let deterministic_error =
        is_known_deterministic_provider_error(detail.as_ref(), error.as_str());

    let code = canonical_code.or(error_code);
    let kind = if matches!(
        status,
        reqwest::StatusCode::BAD_REQUEST | reqwest::StatusCode::PAYLOAD_TOO_LARGE
    ) && crate::provider::retry::is_upstream_auth_error(detail.as_ref())
    {
        ChatFailureKind::AuthError
    } else {
        classify_error(code, error_type, deterministic_error)
    };
    let classification = match kind {
        ChatFailureKind::RateLimited => ProviderFailureClassification {
            kind: ProviderFailureKind::RateLimited,
            disposition: RetryDisposition::Retryable,
        },
        ChatFailureKind::AuthError => ProviderFailureClassification {
            kind: ProviderFailureKind::AuthError,
            disposition: RetryDisposition::FailFast,
        },
        ChatFailureKind::ContractError => ProviderFailureClassification {
            kind: ProviderFailureKind::ContractError,
            disposition: RetryDisposition::FailFast,
        },
        ChatFailureKind::ServerError => ProviderFailureClassification {
            kind: ProviderFailureKind::ServerError,
            disposition: RetryDisposition::Retryable,
        },
    };

    let detail = if let Some(detail) = detail.as_ref() {
        format_upstream_error_detail(detail)
    } else if let Some(code) = error_code {
        format!("{code}: {error_message}")
    } else {
        format!("{error_type}: {error_message}")
    };

    let throttle = (classification.kind == ProviderFailureKind::RateLimited)
        .then(|| crate::provider::retry::provider_throttle_metadata(retry_after));
    crate::provider::retry::provider_transport_error_with_code_and_retry_after(
        classification,
        code,
        Some(status.as_u16()),
        Some(crate::provider::ProviderTransportDiagnostics {
            stage: "response_status".into(),
            streaming: Some(streaming),
            response_stream_started: Some(false),
            provider: Some("openai".into()),
            model_ref: model_ref.map(ToString::to_string),
            url: url.map(crate::provider::retry::sanitize_transport_url),
            status: Some(status.as_u16()),
            stream_read_error: None,
            stream_body_bytes_received: None,
            stream_chunk_count: None,
            sse_event_count: None,
            reqwest: None,
            context_budget: None,
            http_trace: trace.and_then(|trace| trace.diagnostics(Some(status.as_u16()))),
            quota_identity: None,
            retry_after_not_before: retry_after.map(|hint| hint.not_before),
            throttle,
            source_chain: Vec::new(),
        }),
        retry_after.map(|hint| hint.delay),
        format!("{}: {}", context, detail),
    )
}

#[cfg(any(test, feature = "runtime-tests"))]
#[allow(dead_code)]
pub async fn send_chat_completion_stream_request(
    client: &Client,
    url: String,
    body: Value,
    headers: Vec<(&str, String)>,
) -> Result<ParsedOpenAiResponse> {
    let mut request = client.post(&url).header("content-type", "application/json");
    for (name, value) in headers {
        request = request.header(name, value);
    }

    let timeouts = super::super::super::http_timeouts();
    let response = send_openai_request(
        request.json(&body),
        "OpenAI Chat Completions streaming request failed",
        "request_send",
        "openai",
        Some(&provider_model_ref("openai", &body)),
        Some(url.as_str()),
        RequestDeadline::FullRequest,
        timeouts,
        None,
        None,
    )
    .await?;

    if !response.status().is_success() {
        let status = response.status();
        let retry_after = parse_retry_after(response.headers());
        let body = match tokio::time::timeout(timeouts.body, response.text()).await {
            Ok(Ok(text)) => text,
            _ => String::new(),
        };
        return Err(classify_chat_completion_status_error(
            "OpenAI Chat Completions streaming request failed",
            status,
            body,
            None,
            None,
            None,
            retry_after,
            true,
        ));
    }

    let response = read_chat_completion_stream(response)
        .await
        .map_err(|error| {
            crate::provider::retry::set_provider_transport_response_stream_started(error, true)
        })?;
    parse_buffered_chat_completion_response(response)
}

#[cfg(any(test, feature = "runtime-tests"))]
#[allow(dead_code)]
async fn read_chat_completion_stream(response: Response) -> Result<Value> {
    const MAX_STREAMED_EVENTS: usize = 128;
    let mut streamed_events = Vec::new();

    let mut response = response;
    let mut pending = String::new();
    let mut data_lines = Vec::new();
    let mut text_decoder = crate::utf8::IncrementalUtf8LossyDecoder::new();

    while let Some(chunk) = response.chunk().await.map_err(|error| {
        crate::provider::retry::classify_reqwest_transport_error_with_trace(
            "OpenAI Chat Completions streaming response failed",
            "streaming_response_body",
            "openai",
            None,
            None,
            error,
            None,
        )
    })? {
        pending.push_str(&text_decoder.push(&chunk));
        while let Some(newline_idx) = pending.find('\n') {
            let mut line = pending[..newline_idx].to_string();
            pending.drain(..newline_idx + 1);
            if line.ends_with('\r') {
                line.pop();
            }
            if line.is_empty() {
                if let Some(event) = process_chat_completion_sse_event(&mut data_lines)? {
                    match event {
                        ChatCompletionSseEvent::ContentDelta(delta) => {
                            if streamed_events.len() >= MAX_STREAMED_EVENTS {
                                return Err(invalid_response_error(
                                    "Chat Completions streaming exceeded maximum event count",
                                    "max_streamed_events_exceeded",
                                ));
                            }
                            streamed_events.push(json!({"delta": {"content": delta}}));
                        }
                        ChatCompletionSseEvent::ToolCallDelta(tool_call_delta) => {
                            if streamed_events.len() >= MAX_STREAMED_EVENTS {
                                return Err(invalid_response_error(
                                    "Chat Completions streaming exceeded maximum event count",
                                    "max_streamed_events_exceeded",
                                ));
                            }
                            // Extract the tool_calls array and store in delta format
                            if let Some(tool_calls_array) = tool_call_delta.get("tool_calls") {
                                streamed_events
                                    .push(json!({"delta": {"tool_calls": tool_calls_array}}));
                            }
                        }
                        ChatCompletionSseEvent::Done => {
                            // Stream ended
                            break;
                        }
                    }
                }
                continue;
            }
            if let Some(data) = line.strip_prefix("data:") {
                data_lines.push(data.trim_start().to_string());
            }
        }
    }

    pending.push_str(&text_decoder.finish());
    // Process remaining data
    if !pending.is_empty() {
        let line = pending.trim();
        if let Some(data) = line.strip_prefix("data:") {
            data_lines.push(data.trim_start().to_string());
        }
    }

    // Process final event
    if let Some(event) = process_chat_completion_sse_event(&mut data_lines)? {
        match event {
            ChatCompletionSseEvent::ContentDelta(delta) => {
                if streamed_events.len() >= MAX_STREAMED_EVENTS {
                    return Err(invalid_response_error(
                        "Chat Completions streaming exceeded maximum event count",
                        "max_streamed_events_exceeded",
                    ));
                }
                streamed_events.push(json!({"delta": {"content": delta}}));
            }
            ChatCompletionSseEvent::ToolCallDelta(tool_call_delta) => {
                if streamed_events.len() >= MAX_STREAMED_EVENTS {
                    return Err(invalid_response_error(
                        "Chat Completions streaming exceeded maximum event count",
                        "max_streamed_events_exceeded",
                    ));
                }
                // Extract the tool_calls array and store in delta format
                if let Some(tool_calls_array) = tool_call_delta.get("tool_calls") {
                    streamed_events.push(json!({"delta": {"tool_calls": tool_calls_array}}));
                }
            }
            ChatCompletionSseEvent::Done => {}
        }
    }

    // Accumulate streamed events into final response
    let accumulated = accumulate_chat_completion_stream_events(streamed_events)?;
    Ok(accumulated)
}

#[cfg(test)]
mod retry_after_tests;
