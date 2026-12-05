use crate::{
    chat_completions::{self, RequestBody},
    CallContext, ClientError, CompletionRequest, CompletionResponse, ContentPart, Message,
    ModelClient, RequestExtensions, ResponseExtensions, ResponseFormat, Role, ToolCall, Usage,
};
use async_trait::async_trait;
use reqwest::{
    header::{HeaderMap, HeaderName, HeaderValue, AUTHORIZATION, CONTENT_TYPE},
    Client,
};
use serde_json::{json, Map, Value};
use std::{collections::BTreeMap, time::Duration};

/// Configuration for an OpenAI Chat Completions-compatible endpoint.
#[derive(Clone)]
pub struct OpenAiCompatibleConfig {
    pub base_url: String,
    pub api_key: Option<String>,
    pub timeout: Duration,
    pub headers: BTreeMap<String, String>,
}

impl std::fmt::Debug for OpenAiCompatibleConfig {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let header_names = self.headers.keys().collect::<Vec<_>>();
        formatter
            .debug_struct("OpenAiCompatibleConfig")
            .field("base_url", &self.base_url)
            .field("api_key", &self.api_key.as_ref().map(|_| "[redacted]"))
            .field("timeout", &self.timeout)
            .field("header_names", &header_names)
            .finish()
    }
}

impl Default for OpenAiCompatibleConfig {
    fn default() -> Self {
        Self {
            base_url: "https://api.openai.com/v1".to_string(),
            api_key: None,
            timeout: Duration::from_secs(120),
            headers: BTreeMap::new(),
        }
    }
}

/// Minimal transport for providers exposing the OpenAI Chat Completions wire
/// contract. It intentionally does not implement retries or fallback.
#[derive(Clone)]
pub struct OpenAiCompatibleClient {
    client: Client,
    base_url: String,
    api_key: Option<String>,
    headers: HeaderMap,
}

impl std::fmt::Debug for OpenAiCompatibleClient {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let header_names = self.headers.keys().collect::<Vec<_>>();
        formatter
            .debug_struct("OpenAiCompatibleClient")
            .field("base_url", &self.base_url)
            .field("api_key", &self.api_key.as_ref().map(|_| "[redacted]"))
            .field("header_names", &header_names)
            .finish()
    }
}

impl OpenAiCompatibleClient {
    pub fn new(config: OpenAiCompatibleConfig) -> Result<Self, ClientError> {
        let base_url = config.base_url.trim_end_matches('/').to_string();
        if !(base_url.starts_with("http://") || base_url.starts_with("https://")) {
            return Err(ClientError::InvalidConfiguration(
                "base_url must start with http:// or https://".to_string(),
            ));
        }

        let mut headers = HeaderMap::new();
        for (name, value) in config.headers {
            let name = HeaderName::try_from(name.as_str()).map_err(|error| {
                ClientError::InvalidConfiguration(format!("invalid header name: {error}"))
            })?;
            let value = HeaderValue::try_from(value.as_str()).map_err(|error| {
                ClientError::InvalidConfiguration(format!("invalid header value: {error}"))
            })?;
            headers.insert(name, value);
        }

        let client = Client::builder()
            .default_headers(headers.clone())
            .timeout(config.timeout)
            .build()
            .map_err(|error| ClientError::InvalidConfiguration(error.to_string()))?;

        Ok(Self {
            client,
            base_url,
            api_key: config.api_key.filter(|value| !value.trim().is_empty()),
            headers,
        })
    }

    pub fn chat_completions_url(&self) -> String {
        format!("{}/chat/completions", self.base_url)
    }

    /// Lower a provider-neutral request to the OpenAI-compatible JSON shape.
    pub fn build_request_body(request: &CompletionRequest) -> Result<Value, ClientError> {
        validate_request(request)?;

        let mut body = RequestBody {
            model: &request.model,
            messages: request
                .messages
                .iter()
                .map(message_to_json)
                .collect::<Result<_, _>>()?,
            output_limit: request.max_output_tokens.map(|limit| ("max_tokens", limit)),
            stream: request.stream,
            tools: request
                .tools
                .iter()
                .map(|tool| {
                    chat_completions::function_tool(
                        &tool.name,
                        tool.description.as_deref(),
                        &tool.parameters,
                        tool.strict,
                    )
                })
                .collect(),
            tool_choice: None,
            prompt_cache_key: None,
            reasoning_effort: None,
        }
        .encode();

        if let Some(response_format) = &request.response_format {
            body.insert(
                "response_format".to_string(),
                response_format_to_json(response_format),
            );
        }

        lower_extensions(&mut body, &request.extensions);
        Ok(Value::Object(body))
    }

    fn authorization_header(&self) -> Result<Option<HeaderValue>, ClientError> {
        self.api_key
            .as_deref()
            .map(|key| {
                HeaderValue::try_from(format!("Bearer {key}")).map_err(|error| {
                    ClientError::InvalidConfiguration(format!(
                        "api key cannot be encoded as a header: {error}"
                    ))
                })
            })
            .transpose()
    }

    fn request_id(headers: &HeaderMap) -> Option<String> {
        ["x-request-id", "request-id", "openai-request-id"]
            .iter()
            .find_map(|name| headers.get(*name))
            .and_then(|value| value.to_str().ok())
            .map(ToString::to_string)
    }
}

#[async_trait]
impl ModelClient for OpenAiCompatibleClient {
    fn provider_name(&self) -> &str {
        "openai-compatible"
    }

    async fn complete(
        &self,
        context: &CallContext,
        request: CompletionRequest,
    ) -> Result<CompletionResponse, ClientError> {
        if request.stream {
            return Err(ClientError::Unsupported(
                "streaming responses are not part of the first transport slice".to_string(),
            ));
        }

        let body = Self::build_request_body(&request)?;
        let mut request_builder = self
            .client
            .post(self.chat_completions_url())
            .headers(self.headers.clone())
            .header(CONTENT_TYPE, "application/json")
            .json(&body);

        if let Some(authorization) = self.authorization_header()? {
            request_builder = request_builder.header(AUTHORIZATION, authorization);
        }
        if let Some(request_id) = context.request_id.as_deref() {
            request_builder = request_builder.header("x-client-request-id", request_id);
        }
        for (name, value) in &context.headers {
            let name = HeaderName::try_from(name.as_str()).map_err(|error| {
                ClientError::InvalidRequest(format!("invalid request header name: {error}"))
            })?;
            let value = HeaderValue::try_from(value.as_str()).map_err(|error| {
                ClientError::InvalidRequest(format!("invalid request header value: {error}"))
            })?;
            request_builder = request_builder.header(name, value);
        }
        if let Some(timeout) = context.timeout {
            request_builder = request_builder.timeout(timeout);
        }

        let response = request_builder
            .send()
            .await
            .map_err(|error| ClientError::Transport(error.to_string()))?;
        let response_headers = response.headers().clone();
        let request_id = Self::request_id(&response_headers);
        let status = response.status();
        let body = response
            .text()
            .await
            .map_err(|error| ClientError::Transport(error.to_string()))?;

        if !status.is_success() {
            return Err(ClientError::Http {
                status: status.as_u16(),
                request_id,
                body,
            });
        }

        let value: Value =
            serde_json::from_str(&body).map_err(|error| ClientError::Decode(error.to_string()))?;
        parse_response(value)
    }
}

fn validate_request(request: &CompletionRequest) -> Result<(), ClientError> {
    if request.model.trim().is_empty() {
        return Err(ClientError::InvalidRequest(
            "model must not be empty".to_string(),
        ));
    }
    if request.messages.is_empty() {
        return Err(ClientError::InvalidRequest(
            "at least one message is required".to_string(),
        ));
    }
    if request.continuation.is_some() {
        return Err(ClientError::Unsupported(
            "continuation is not supported by the OpenAI-compatible transport until request replay is implemented"
                .to_string(),
        ));
    }
    Ok(())
}

fn message_to_json(message: &Message) -> Result<Value, ClientError> {
    let content = match message.content.as_slice() {
        [] => Value::Null,
        [ContentPart::Text { text }] => Value::String(text.clone()),
        _ => Value::Array(message.content.iter().map(content_part_to_json).collect()),
    };
    if !message.tool_calls.is_empty() && message.role != Role::Assistant {
        return Err(ClientError::InvalidRequest(
            "tool calls require an assistant message".to_string(),
        ));
    }
    let tool_calls = message
        .tool_calls
        .iter()
        .map(|call| {
            chat_completions::function_call(&call.id, &call.name, &call.arguments).map_err(
                |error| {
                    ClientError::InvalidRequest(format!(
                        "failed to serialize tool call arguments: {error}"
                    ))
                },
            )
        })
        .collect::<Result<_, _>>()?;
    Ok(chat_completions::message(
        message.role,
        content,
        tool_calls,
        message.tool_call_id.as_deref(),
    ))
}

fn content_part_to_json(part: &ContentPart) -> Value {
    match part {
        ContentPart::Text { text } => json!({ "type": "text", "text": text }),
        ContentPart::ImageUrl { image_url } => json!({
            "type": "image_url",
            "image_url": {
                "url": image_url.url,
                "detail": image_url.detail,
            }
        }),
    }
}

fn response_format_to_json(response_format: &ResponseFormat) -> Value {
    match response_format {
        ResponseFormat::JsonSchema {
            name,
            schema,
            strict,
        } => json!({
            "type": "json_schema",
            "json_schema": {
                "name": name,
                "schema": schema,
                "strict": strict,
            }
        }),
    }
}

fn lower_extensions(body: &mut Map<String, Value>, extensions: &RequestExtensions) {
    if let Some(reasoning_effort) = &extensions.reasoning_effort {
        body.entry("reasoning_effort".to_string())
            .or_insert_with(|| Value::String(reasoning_effort.clone()));
    }
    if let Some(search) = &extensions.native_web_search {
        body.entry("web_search_options".to_string())
            .or_insert_with(|| {
                json!({
                    "search_context_size": search.kind,
                    "query": search.query,
                })
            });
    }
    if let Some(cache) = &extensions.cache {
        if let Some(key) = &cache.key {
            body.entry("prompt_cache_key".to_string())
                .or_insert_with(|| Value::String(key.clone()));
        }
        if let Some(retention) = &cache.retention {
            body.entry("prompt_cache_retention".to_string())
                .or_insert_with(|| Value::String(retention.clone()));
        }
    }
    for (key, value) in &extensions.extra {
        body.entry(key.clone()).or_insert_with(|| value.clone());
    }
}

/// Parse one non-streaming OpenAI Chat Completions response.
///
/// The original JSON is retained in [`CompletionResponse::provider_data`] so
/// an embedding runtime can preserve provider-native fields that are not part
/// of the common contract.
pub fn parse_response(value: Value) -> Result<CompletionResponse, ClientError> {
    parse_response_inner(value, true)
}

/// Parse a response assembled from Chat Completions stream deltas. Streaming
/// argument errors retain the ordinary decode error contract.
pub fn parse_buffered_stream_response(value: Value) -> Result<CompletionResponse, ClientError> {
    parse_response_inner(value, false)
}

fn parse_response_inner(
    value: Value,
    recognize_argument_truncation: bool,
) -> Result<CompletionResponse, ClientError> {
    let choices = value
        .get("choices")
        .and_then(Value::as_array)
        .ok_or_else(|| ClientError::Decode("response is missing choices".to_string()))?;
    let choice = choices
        .first()
        .ok_or_else(|| ClientError::Decode("response choices are empty".to_string()))?;
    let raw_message = choice
        .get("message")
        .ok_or_else(|| ClientError::Decode("response is missing message".to_string()))?;
    let mut message = parse_message(raw_message)?;
    let finish_reason = choice
        .get("finish_reason")
        .and_then(Value::as_str)
        .map(ToString::to_string);
    let mut tool_calls = Vec::new();
    let mut truncated = None;
    if let Some(calls) = raw_message.get("tool_calls").and_then(Value::as_array) {
        for call in calls {
            match parse_tool_call(
                call,
                recognize_argument_truncation && finish_reason.as_deref() == Some("length"),
            ) {
                Ok(call) => tool_calls.push(call),
                Err(error @ ClientError::OutputTruncated { .. }) => {
                    // Finish validating the batch: a structural error takes
                    // precedence over EOF, and neither can emit partial calls.
                    truncated.get_or_insert(error);
                }
                Err(error) => return Err(error),
            }
        }
    }
    if let Some(error) = truncated {
        return Err(error);
    }
    message.tool_calls = tool_calls.clone();
    let has_supported_content = message.content.iter().any(|part| match part {
        ContentPart::Text { text } => !text.is_empty(),
        ContentPart::ImageUrl { .. } => true,
    });
    if !has_supported_content && tool_calls.is_empty() && finish_reason.is_none() {
        return Err(ClientError::Decode(
            "response contained no supported content".to_string(),
        ));
    }

    let id = value
        .get("id")
        .and_then(Value::as_str)
        .map(ToString::to_string);
    Ok(CompletionResponse {
        continuation: None,
        id,
        model: value
            .get("model")
            .and_then(Value::as_str)
            .map(ToString::to_string),
        message,
        tool_calls,
        finish_reason,
        usage: parse_usage(value.get("usage")),
        extensions: ResponseExtensions {
            reasoning: raw_message
                .get("reasoning")
                .cloned()
                .or_else(|| raw_message.get("reasoning_content").cloned()),
            extra: BTreeMap::new(),
        },
        provider_data: value,
    })
}

fn parse_message(value: &Value) -> Result<Message, ClientError> {
    let role = match value.get("role").and_then(Value::as_str) {
        Some("system") => Role::System,
        Some("user") => Role::User,
        Some("assistant") => Role::Assistant,
        Some("tool") => Role::Tool,
        Some(other) => {
            return Err(ClientError::Decode(format!(
                "unsupported message role {other:?}"
            )))
        }
        None => Role::Assistant,
    };
    let content = match value.get("content") {
        Some(Value::String(text)) if !text.is_empty() => {
            vec![ContentPart::Text { text: text.clone() }]
        }
        Some(Value::String(_)) => Vec::new(),
        Some(Value::Array(parts)) => parts
            .iter()
            .filter_map(|part| match part.get("type").and_then(Value::as_str) {
                Some("text") => {
                    part.get("text")
                        .and_then(Value::as_str)
                        .map(|text| ContentPart::Text {
                            text: text.to_string(),
                        })
                }
                _ => None,
            })
            .collect(),
        Some(Value::Null) | None => Vec::new(),
        Some(other) => {
            return Err(ClientError::Decode(format!(
                "unsupported message content: {other}"
            )))
        }
    };
    Ok(Message {
        role,
        content,
        tool_calls: Vec::new(),
        tool_call_id: value
            .get("tool_call_id")
            .and_then(Value::as_str)
            .map(ToString::to_string),
    })
}

fn parse_tool_call(value: &Value, ended_at_length: bool) -> Result<ToolCall, ClientError> {
    let function = value
        .get("function")
        .ok_or_else(|| ClientError::Decode("tool call is missing function".to_string()))?;
    let arguments = match parse_tool_arguments(function.get("arguments"), ended_at_length) {
        Err(error @ ClientError::OutputTruncated { .. }) => Err(error),
        result => Ok(result?),
    };
    let id = value
        .get("id")
        .and_then(Value::as_str)
        .ok_or_else(|| ClientError::Decode("tool call is missing id".to_string()))?;
    let name = function
        .get("name")
        .and_then(Value::as_str)
        .ok_or_else(|| ClientError::Decode("tool call function is missing name".to_string()))?;
    Ok(ToolCall {
        id: id.to_string(),
        name: name.to_string(),
        arguments: arguments?,
    })
}

fn parse_tool_arguments(
    arguments: Option<&Value>,
    ended_at_length: bool,
) -> Result<Value, ClientError> {
    Ok(match arguments {
        Some(Value::String(arguments)) if arguments.trim().is_empty() => json!({}),
        Some(Value::String(arguments)) => serde_json::from_str(arguments).map_err(|error| {
            if ended_at_length && error.is_eof() {
                ClientError::OutputTruncated {
                    arguments_bytes: u32::try_from(arguments.len()).unwrap_or(u32::MAX),
                }
            } else if ended_at_length {
                ClientError::Decode("invalid tool call arguments JSON".to_string())
            } else {
                ClientError::Decode(format!("invalid tool call arguments JSON: {error}"))
            }
        })?,
        Some(Value::Null) | None => json!({}),
        Some(arguments) => arguments.clone(),
    })
}

fn parse_usage(value: Option<&Value>) -> Option<Usage> {
    let value = value?;
    Some(Usage {
        input_tokens: value
            .get("prompt_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0),
        output_tokens: value
            .get("completion_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0),
        total_tokens: value
            .get("total_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0),
        cached_input_tokens: value
            .get("prompt_tokens_details")
            .and_then(|details| details.get("cached_tokens"))
            .and_then(Value::as_u64),
    })
}

#[cfg(test)]
mod tests;
