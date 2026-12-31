use super::super::*;
use super::compaction::error_status;
use super::parse::{
    parse_native_web_search_response_with_transport_state,
    parse_openai_image_generation_response_with_transport_state,
    parse_openai_response_with_transport_state, read_openai_streaming_response_with_context,
};

type OpenAiResponsesParseFn = fn(Value) -> Result<ParsedOpenAiResponse>;

pub async fn send_openai_responses_request(
    client: &Client,
    url: String,
    body: Value,
    headers: Vec<(&str, String)>,
    timeouts: HttpTimeouts,
    trace: Option<&ProviderHttpTrace>,
    agent_id: Option<&str>,
    provider: &str,
    model_ref: &str,
    dispatch_guard: Option<&dyn ProviderDispatchGuard>,
) -> Result<ParsedOpenAiResponse> {
    send_openai_responses_request_and_parse(
        client,
        url,
        body,
        headers,
        timeouts,
        trace,
        agent_id,
        provider,
        model_ref,
        dispatch_guard,
        parse_openai_response_with_transport_state,
    )
    .await
}

/// Standalone native web search variant of [`send_openai_responses_request`]:
/// identical transport validation and error classification, but parsed with
/// the standalone search parser so a completed search without answer text
/// is a successful outcome instead of a parse failure.
pub(in super::super) async fn send_native_web_search_request(
    client: &Client,
    url: String,
    body: Value,
    headers: Vec<(&str, String)>,
    timeouts: HttpTimeouts,
    trace: Option<&ProviderHttpTrace>,
    agent_id: Option<&str>,
    provider: &str,
    model_ref: &str,
    dispatch_guard: Option<&dyn ProviderDispatchGuard>,
) -> Result<ParsedOpenAiResponse> {
    send_openai_responses_request_and_parse(
        client,
        url,
        body,
        headers,
        timeouts,
        trace,
        agent_id,
        provider,
        model_ref,
        dispatch_guard,
        parse_native_web_search_response_with_transport_state,
    )
    .await
}

async fn send_openai_responses_request_and_parse(
    client: &Client,
    url: String,
    body: Value,
    headers: Vec<(&str, String)>,
    timeouts: HttpTimeouts,
    trace: Option<&ProviderHttpTrace>,
    agent_id: Option<&str>,
    provider: &str,
    model_ref: &str,
    dispatch_guard: Option<&dyn ProviderDispatchGuard>,
    parse: OpenAiResponsesParseFn,
) -> Result<ParsedOpenAiResponse> {
    let result: Result<ParsedOpenAiResponse> = async {
        let request_trace = trace.and_then(|trace| {
            trace.begin_request(
                agent_id,
                provider,
                Some(model_ref),
                url.as_str(),
                "responses",
                &headers,
                &body,
            )
        });
        let mut request = client.post(&url).header("content-type", "application/json");
        for (name, value) in headers {
            request = request.header(name, value);
        }

        let request_started_at = chrono::Utc::now();
        let response = send_openai_request(
            request.body(serde_json::to_vec(&body)?),
            "OpenAI-style request failed",
            "request_send",
            provider,
            Some(model_ref),
            Some(url.as_str()),
            RequestDeadline::FullRequest,
            timeouts,
            request_trace.as_ref(),
            dispatch_guard,
        )
        .await?;
        let response_headers_at = chrono::Utc::now();
        trace_response_headers(
            request_trace.as_ref(),
            response.status(),
            response.headers(),
        );
        let provider_request_id = provider_request_id_from_headers(response.headers());

        if !response.status().is_success() {
            let status = response.status();
            let retry_after = parse_retry_after(response.headers());
            let body = read_error_response_body(response, timeouts, request_trace.as_ref()).await?;
            return Err(crate::provider::retry::set_provider_transport_streaming(
                classify_status_error_with_trace(
                    "OpenAI-style request failed",
                    "response_status",
                    Some(provider),
                    Some(model_ref),
                    Some(url.as_str()),
                    status,
                    body,
                    request_trace.as_ref(),
                    retry_after,
                ),
                false,
            ));
        }

        let body = match tokio::time::timeout(timeouts.body, response.text()).await {
            Ok(Ok(text)) => text,
            Ok(Err(error)) => {
                return Err(classify_reqwest_transport_error_with_trace(
                    "OpenAI-style response body failed",
                    "response_body",
                    provider,
                    Some(model_ref),
                    Some(url.as_str()),
                    error,
                    request_trace.as_ref(),
                ));
            }
            Err(_elapsed) => {
                return Err(timeout_transport_error_with_trace(
                    "OpenAI-style response body read timed out",
                    "response_body",
                    provider,
                    Some(model_ref),
                    Some(url.as_str()),
                    format!("timed out after {:?}", timeouts.body),
                    request_trace.as_ref(),
                ));
            }
        };
        let response_body_completed_at = chrono::Utc::now();
        trace_response_body(request_trace.as_ref(), &body);
        let parsed: Value = serde_json::from_str(&body)
            .map_err(|error| invalid_response_error("invalid OpenAI-style JSON", error))?;
        let parsed = parse(parsed)?;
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
    .await;
    if let Some(guard) = dispatch_guard {
        guard.after_request(result.as_ref().map(|parsed| Some(&parsed.response)))?;
    }
    result
}

pub(in super::super) async fn retry_openai_responses_with_lossless_replay(
    client: &Client,
    url: String,
    plan: &OpenAiRequestPlan,
    headers: Vec<(&str, String)>,
    timeouts: HttpTimeouts,
    trace: Option<&ProviderHttpTrace>,
    agent_id: Option<&str>,
    error: anyhow::Error,
    diagnostics: &mut ProviderRequestDiagnostics,
    final_provider_input: &mut Vec<Value>,
    final_replay_loss_reason: &mut Option<String>,
    provider: &str,
    model_ref: &str,
    dispatch_guard: Option<&dyn ProviderDispatchGuard>,
) -> Result<ParsedOpenAiResponse> {
    if !matches!(error_status(&error), Some(400..=499))
        || plan.body.get("previous_response_id").is_none()
    {
        return Err(error);
    }
    let Some((fallback_body, fallback_provider_input)) = plan.fallback_replay.clone() else {
        return Err(error).with_context(|| {
            format!(
                "OpenAI Responses continuation failed and Holon refused provider-window replay because it would lose {}",
                plan.replay_loss_reason
                    .as_deref()
                    .unwrap_or("server-side response context")
            )
        });
    };
    *final_provider_input = fallback_provider_input;
    *final_replay_loss_reason = None;
    diagnostics.request_lowering_mode = "provider_window_replay".into();
    if let Some(continuation) = diagnostics.incremental_continuation.as_mut() {
        continuation.status = "fallback_provider_window_replay".into();
        continuation.fallback_reason = Some("previous_response_id_rejected".into());
        continuation.server_side_context_may_be_lost = None;
    }
    let mut stable_shape = fallback_body.clone();
    if let Some(object) = stable_shape.as_object_mut() {
        object.remove("input");
        object.remove("previous_response_id");
    }
    diagnostics.stable_prefix = Some(openai_stable_prefix_diagnostics(
        &fallback_body,
        &stable_shape,
        final_provider_input,
        diagnostics,
    ));
    send_openai_responses_request(
        client,
        url,
        fallback_body,
        headers,
        timeouts,
        trace,
        agent_id,
        provider,
        model_ref,
        dispatch_guard,
    )
    .await
}

pub(in super::super) async fn send_openai_responses_streaming_request(
    client: &Client,
    url: String,
    body: Value,
    headers: Vec<(&str, String)>,
    timeouts: HttpTimeouts,
    trace: Option<&ProviderHttpTrace>,
    agent_id: Option<&str>,
    provider: &str,
    model_ref: &str,
    dispatch_guard: Option<&dyn ProviderDispatchGuard>,
) -> Result<ParsedOpenAiResponse> {
    send_openai_responses_streaming_request_ref(
        client,
        url,
        &body,
        headers,
        timeouts,
        trace,
        agent_id,
        provider,
        model_ref,
        dispatch_guard,
    )
    .await
}

pub async fn send_openai_responses_streaming_request_ref(
    client: &Client,
    url: String,
    body: &Value,
    headers: Vec<(&str, String)>,
    timeouts: HttpTimeouts,
    trace: Option<&ProviderHttpTrace>,
    agent_id: Option<&str>,
    provider: &str,
    model_ref: &str,
    dispatch_guard: Option<&dyn ProviderDispatchGuard>,
) -> Result<ParsedOpenAiResponse> {
    send_openai_responses_streaming_request_and_parse(
        client,
        url,
        body,
        headers,
        timeouts,
        trace,
        agent_id,
        provider,
        model_ref,
        dispatch_guard,
        parse_openai_response_with_transport_state,
    )
    .await
}

/// Standalone native web search variant of
/// [`send_openai_responses_streaming_request`]: identical transport
/// validation (including the terminal response event) and error
/// classification, but parsed with the standalone search parser so a
/// completed search without answer text is a successful outcome.
pub(in super::super) async fn send_native_web_search_streaming_request(
    client: &Client,
    url: String,
    body: Value,
    headers: Vec<(&str, String)>,
    timeouts: HttpTimeouts,
    trace: Option<&ProviderHttpTrace>,
    agent_id: Option<&str>,
    provider: &str,
    model_ref: &str,
    dispatch_guard: Option<&dyn ProviderDispatchGuard>,
) -> Result<ParsedOpenAiResponse> {
    send_openai_responses_streaming_request_and_parse(
        client,
        url,
        &body,
        headers,
        timeouts,
        trace,
        agent_id,
        provider,
        model_ref,
        dispatch_guard,
        parse_native_web_search_response_with_transport_state,
    )
    .await
}

pub(in super::super) async fn send_openai_image_generation_streaming_request(
    client: &Client,
    url: String,
    body: &Value,
    headers: Vec<(&str, String)>,
    timeouts: HttpTimeouts,
    trace: Option<&ProviderHttpTrace>,
    agent_id: Option<&str>,
    provider: &str,
    model_ref: &str,
    dispatch_guard: Option<&dyn ProviderDispatchGuard>,
) -> Result<ParsedOpenAiResponse> {
    send_openai_responses_streaming_request_and_parse(
        client,
        url,
        &body,
        headers,
        timeouts,
        trace,
        agent_id,
        provider,
        model_ref,
        dispatch_guard,
        parse_openai_image_generation_response_with_transport_state,
    )
    .await
}

async fn send_openai_responses_streaming_request_and_parse(
    client: &Client,
    url: String,
    body: &Value,
    headers: Vec<(&str, String)>,
    timeouts: HttpTimeouts,
    trace: Option<&ProviderHttpTrace>,
    agent_id: Option<&str>,
    provider: &str,
    model_ref: &str,
    dispatch_guard: Option<&dyn ProviderDispatchGuard>,
    parse: OpenAiResponsesParseFn,
) -> Result<ParsedOpenAiResponse> {
    let result: Result<ParsedOpenAiResponse> = async {
        let request_trace = trace.and_then(|trace| {
            trace.begin_request(
                agent_id,
                provider,
                Some(model_ref),
                url.as_str(),
                "responses_streaming",
                &headers,
                &body,
            )
        });
        let mut request = client
            .post(&url)
            .header("content-type", "application/json")
            .header("accept", "text/event-stream");
        for (name, value) in headers {
            request = request.header(name, value);
        }

        let request_started_at = chrono::Utc::now();
        let generates_image = body
            .get("tools")
            .and_then(Value::as_array)
            .is_some_and(|tools| tools.iter().any(|tool| tool["type"] == "image_generation"));
        let deadline = if generates_image {
            RequestDeadline::HeadersOnly
        } else {
            RequestDeadline::TextStream
        };
        let response = send_openai_request(
            request.body(serde_json::to_vec(body)?),
            "OpenAI-style streaming request failed",
            "streaming_request_send",
            provider,
            Some(model_ref),
            Some(url.as_str()),
            deadline,
            timeouts,
            request_trace.as_ref(),
            dispatch_guard,
        )
        .await?;
        let response_headers_at = chrono::Utc::now();
        trace_response_headers(
            request_trace.as_ref(),
            response.status(),
            response.headers(),
        );
        let provider_request_id = provider_request_id_from_headers(response.headers());

        if !response.status().is_success() {
            let status = response.status();
            let retry_after = parse_retry_after(response.headers());
            let body = read_error_response_body(response, timeouts, request_trace.as_ref()).await?;
            return Err(crate::provider::retry::set_provider_transport_streaming(
                classify_status_error_with_trace(
                    if provider == "openai-codex" {
                        openai_codex_status_error_context(status)
                    } else {
                        "OpenAI-style streaming request failed"
                    },
                    "response_status",
                    Some(provider),
                    Some(model_ref),
                    Some(url.as_str()),
                    status,
                    body,
                    request_trace.as_ref(),
                    retry_after,
                ),
                true,
            ));
        }

        // Allow the bounded image payload in both output-item and terminal events.
        let image_stream_limit = generates_image.then_some(96 * 1024 * 1024);
        let terminal_response = read_openai_streaming_response_with_context(
            response,
            timeouts,
            request_trace.as_ref(),
            image_stream_limit,
            provider,
            Some(model_ref),
            Some(url.as_str()),
        )
        .await
        .map_err(|error| {
            crate::provider::retry::set_provider_transport_response_stream_started(error, true)
        })?;
        let response_body_completed_at = chrono::Utc::now();
        let parsed = parse(terminal_response)?;
        let parse_completed_at = chrono::Utc::now();
        Ok(parsed
            .with_provider_request_id(provider_request_id)
            .with_transport_timeline(ProviderTransportTimeline {
                request_started_at,
                response_headers_at,
                response_body_completed_at: Some(response_body_completed_at),
                parse_completed_at,
                streaming: true,
            }))
    }
    .await;
    if let Some(guard) = dispatch_guard {
        guard.after_request(result.as_ref().map(|parsed| Some(&parsed.response)))?;
    }
    result
}
