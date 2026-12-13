//! Application provider wiring, model routing, and built-in tool contracts.

use super::{
    build_candidate, build_openai_responses_request, build_provider_from_config,
    emitted_tool_json_schema, provider_attempt_timeline, provider_doctor, provider_max_attempts,
    validate_emitted_tool_schema, AgentProvider, AnthropicProvider, ConversationMessage,
    GeminiProvider, ModelBlock, OpenAiCodexProvider, OpenAiProvider, PromptContentBlock,
    ProviderAttemptOutcome, ProviderPromptCache, ProviderPromptCapability, ProviderPromptFrame,
    ProviderTurnRequest, ProviderTurnResponse, ToolResultBlock, ToolSchemaContract,
};

#[cfg(holon_lib_test_shard = "c")]
mod anthropic_route_cache;
#[cfg(holon_lib_test_shard = "c")]
mod gemini_generate_content;
#[cfg(holon_lib_test_shard = "c")]
mod live_go_comparison;
#[cfg(any(holon_lib_test_shard = "c", holon_lib_test_shard = "core-a"))]
mod openai_chat_completions;
#[cfg(any(holon_lib_test_shard = "c", holon_lib_test_shard = "core-a"))]
mod openai_responses;
#[cfg(holon_lib_test_shard = "c")]
mod request_headers;
#[cfg(any(holon_lib_test_shard = "c", holon_lib_test_shard = "core-a"))]
mod routing_auth_doctor;
pub(super) mod support;
#[cfg(any(holon_lib_test_shard = "c", holon_lib_test_shard = "core-a"))]
mod tool_schema;
