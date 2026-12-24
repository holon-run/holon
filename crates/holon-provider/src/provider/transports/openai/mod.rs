use crate::openai_chat::{
    has_trailing_version_segment, output_limit_parameter, ChatCompletionsConfig,
    OpenAiChatCompletionsProvider as ChatProvider,
};
use anyhow::{Context, Result};
use async_trait::async_trait;
use chrono::Utc;
use reqwest::{header::HeaderMap, Client, Response};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};

use crate::{
    auth::{
        load_codex_cli_credential, load_codex_oauth_profile_credential,
        load_oauth_profile_credential, oauth_profile_material_credential,
        oauth_provider_config_for_material, refresh_codex_oauth_profile_material,
        refresh_oauth_profile_material, CodexCliCredential, CodexOAuthRefreshFailure,
        OAuthCredential,
    },
    config::{
        load_credential_store_at, save_credential_store_at, CredentialKind, CredentialProfileFile,
        CredentialSource, ProviderBuiltinWebSearchConfig, ProviderRuntimeConfig,
    },
    model_catalog::ModelVerbosity,
    provider::{
        builtin_web_search_probe_turn_request, emitted_tool_json_schema,
        http_trace::{ProviderHttpTrace, ProviderHttpTraceRequest},
        AgentProvider, ContextRetryPreview, ContinuationScopeId, ConversationMessage, ModelBlock,
        ModelToolCallKind, ProviderBuiltinWebSearchCapability, ProviderCacheUsage,
        ProviderDispatchGuard, ProviderGenerateImageRequest, ProviderGenerateImageResponse,
        ProviderGeneratedImage, ProviderIncrementalContinuationDiagnostics,
        ProviderNativeWebSearchDiagnostics, ProviderNativeWebSearchKind,
        ProviderNativeWebSearchRequest, ProviderOpenAiRemoteCompactionDiagnostics,
        ProviderOpenAiRequestControlsDiagnostics, ProviderPromptFrame, ProviderQuotaIdentity,
        ProviderRequestDiagnostics, ProviderResponseFormatDiagnostics,
        ProviderResponseFormatRequest, ProviderStablePrefixDiagnostics,
        ProviderTransportDiagnostics, ProviderTransportTimeline, ProviderTurnRequest,
        ProviderTurnResponse, ToolSchemaContract,
    },
};

use super::super::budget::{effective_output_tokens, preview_context_retry};
#[cfg(test)]
use super::build_http_client;
use super::{
    build_oauth_http_client, read_error_response_body,
    send_provider_request as send_openai_request, HttpTimeouts, ProviderHttpClient,
    RequestDeadline,
};
use crate::provider::retry::{
    classify_reqwest_transport_error_with_trace, classify_status_error_with_trace,
    empty_response_error, extract_upstream_error_detail_from_value, format_upstream_error_detail,
    invalid_response_error, is_known_deterministic_provider_error, parse_retry_after,
    provider_transport_error, set_provider_transport_quota_identity,
    timeout_transport_error_with_trace, ProviderFailureClassification, ProviderFailureKind,
    ProviderTransportError, RetryDisposition,
};
use crate::provider::{
    native_web_search_turn_request, ProviderNativeSearchFailure, ProviderNativeSearchOutcome,
};

mod auth;
pub mod chat;
pub mod continuation;
mod http;
pub mod images;
pub mod responses;

use crate::provider::request_headers::ProviderRequestHeaders;

#[cfg(test)]
use auth::{
    choose_openai_codex_credential, resolve_openai_codex_credential, CredentialStoreRefreshLock,
};
use auth::{
    is_openai_codex_auth_status_error, openai_codex_conversation_headers, openai_codex_headers,
    openai_codex_routing_hint,
};

#[cfg(test)]
use auth::{openai_codex_session_headers, openai_codex_user_agent};

#[cfg(test)]
use images::parse_openai_codex_image_generation_response_items;
use images::{
    build_images_request, build_openai_codex_image_generation_request, openai_images_dialect,
    openai_images_generations_url, send_openai_codex_image_generation_request,
    send_openai_images_request,
};
#[cfg(test)]
use images::{parse_openai_images_response, OpenAiImagesDialect};

#[cfg(any(test, feature = "runtime-tests"))]
pub use chat::{
    accumulate_chat_completion_stream_events, build_chat_completion_messages,
    build_chat_completion_request, classify_openai_chat_completion_error,
    parse_chat_completion_response, send_chat_completion_stream_request,
};
use chat::{
    build_chat_completion_parts, plan_chat_completion_request,
    send_chat_completion_request_with_provider,
};
#[cfg(test)]
use continuation::{incremental_diagnostics, OpenAiProviderWindow};
use continuation::{
    invalidate_openai_continuation, invalidate_openai_continuation_after_failure,
    OpenAiContinuationMismatchDiagnostics, OpenAiContinuationState, OpenAiRequestPlan,
    OpenAiRequestShape,
};

pub use responses::build_openai_responses_request;
#[cfg(any(test, feature = "runtime-tests"))]
pub use responses::{build_openai_input, parse_openai_response};
#[cfg(test)]
use responses::{
    consume_openai_sse_event, latest_openai_compaction_index, native_web_search_diagnostics,
    openai_compaction_trigger_for_request_plan, openai_compaction_trigger_for_window,
    openai_provider_window_compaction_candidate,
};
use responses::{
    maybe_compact_openai_provider_window, maybe_compact_openai_request_plan,
    openai_window_remote_compaction_state, parse_native_web_search_output,
    plan_openai_responses_request, retry_openai_responses_with_lossless_replay,
    send_native_web_search_request, send_native_web_search_streaming_request,
    send_openai_responses_request, send_openai_responses_streaming_request,
    send_openai_responses_streaming_request_ref, update_openai_continuation,
};

use http::{
    provider_model_ref, provider_request_id_from_headers, trace_begin_sse_stream,
    trace_response_body, trace_response_headers, trace_sse_event, trace_stream_chunk,
    trace_stream_terminal,
};

#[derive(Clone)]
pub struct OpenAiProvider {
    http: ProviderHttpClient,
    request_headers: ProviderRequestHeaders,
    provider_id: String,
    route_provider: String,
    route_endpoint: String,
    base_url: String,
    auth: OpenAiBearerAuth,
    quota_identity: Option<ProviderQuotaIdentity>,
    model: String,
    max_output_tokens: u32,
    context_window_tokens: Option<usize>,
    reasoning_effort: Option<String>,
    service_tier: Option<crate::config::ServiceTier>,
    endpoint_contract: OpenAiResponsesEndpointContract,
    builtin_web_search: Option<ProviderBuiltinWebSearchConfig>,
    compaction_policy: OpenAiCompactionPolicy,
    trace_home_dir: PathBuf,
    continuation: Arc<Mutex<OpenAiContinuationState>>,
}

#[derive(Clone)]
pub struct OpenAiBearerAuth {
    client: Client,
    provider_id: String,
    /// OAuth protocol selection key; follows the route provider so a plan
    /// alias still resolves its parent provider's OAuth configuration.
    oauth_provider_key: String,
    api_key: Option<String>,
    credential_profile: Option<String>,
    credential_material: Option<String>,
    credential_store_path: Option<PathBuf>,
}

#[derive(Clone)]
pub struct OpenAiCodexProvider {
    http: ProviderHttpClient,
    request_headers: ProviderRequestHeaders,
    oauth_client: Client,
    provider_id: String,
    base_url: String,
    credential_profile: Option<String>,
    credential_material: Option<String>,
    credential_external: Option<String>,
    credential_store_path: Option<PathBuf>,
    quota_identity: ProviderQuotaIdentity,
    codex_home: std::path::PathBuf,
    originator: String,
    model: String,
    max_output_tokens: u32,
    context_window_tokens: Option<usize>,
    reasoning_effort: Option<String>,
    service_tier: Option<crate::config::ServiceTier>,
    supports_reasoning: bool,
    verbosity: Option<ModelVerbosity>,
    builtin_web_search: Option<ProviderBuiltinWebSearchConfig>,
    compaction_policy: OpenAiCompactionPolicy,
    trace_home_dir: PathBuf,
    continuation: Arc<Mutex<OpenAiContinuationState>>,
}

/// Runtime integration for the Chat Completions adapter in holon-provider.
#[derive(Clone)]
pub struct OpenAiChatCompletionsProvider {
    http: ProviderHttpClient,
    transport: ChatProvider,
    request_headers: ProviderRequestHeaders,
    provider_id: String,
    route_provider: String,
    /// OAuth credential source for providers that authenticate with a
    /// Holon-managed OAuth profile instead of a static API key.
    auth: Option<OpenAiBearerAuth>,
    quota_identity: Option<ProviderQuotaIdentity>,
    trace_home_dir: PathBuf,
    continuation: Arc<Mutex<OpenAiContinuationState>>,
    token_counter: chat::LlamaCppTokenCounter,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OpenAiResponsesTransportContract {
    StandardJson,
    CodexStreaming,
    DeepSeekStreaming,
}

impl OpenAiResponsesTransportContract {
    fn wire_tool_name<'a>(self, name: &'a str) -> &'a str {
        if self == Self::DeepSeekStreaming && name == "ApplyPatch" {
            "apply_patch"
        } else {
            name
        }
    }

    fn internal_tool_name<'a>(self, name: &'a str) -> &'a str {
        if self == Self::DeepSeekStreaming && name == "apply_patch" {
            "ApplyPatch"
        } else {
            name
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OpenAiResponsesContinuationContract {
    Standard,
    StoreResponsesAndOmitInstructionsWithPreviousResponseId,
    FullHistoryOnly,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum OpenAiResponsesRemoteCompactionContract {
    Supported,
    Unsupported,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct OpenAiResponsesEndpointContract {
    transport: OpenAiResponsesTransportContract,
    continuation: OpenAiResponsesContinuationContract,
    remote_compaction: OpenAiResponsesRemoteCompactionContract,
}

const OPENAI_RESPONSES_COMPACT_ENDPOINT_KIND: &str = "responses_compact";

#[derive(Clone, Copy, Debug)]
pub struct OpenAiCompactionPolicy {
    pub trigger_input_tokens: u64,
}

fn request_agent_id(request: &ProviderTurnRequest) -> Option<&str> {
    request
        .prompt_frame
        .cache
        .as_ref()
        .map(|cache| cache.agent_id.as_str())
}

fn openai_codex_coarse_quota_identity(
    provider_config: &ProviderRuntimeConfig,
) -> ProviderQuotaIdentity {
    let credential_scope = provider_config
        .auth
        .profile
        .as_deref()
        .or(provider_config.auth.external.as_deref())
        .unwrap_or("default");
    ProviderQuotaIdentity::coarse(
        "provider-credential",
        &format!(
            "{}:{credential_scope}",
            provider_config.route_provider.as_str()
        ),
    )
}

fn openai_responses_url(base_url: &str) -> String {
    format!("{}/responses", base_url.trim_end_matches('/'))
}

fn openai_responses_compact_url(base_url: &str) -> String {
    format!("{}/responses/compact", base_url.trim_end_matches('/'))
}

fn openai_codex_api_base_url(base_url: &str) -> String {
    let base_url = base_url.trim_end_matches('/');
    if base_url.ends_with("/codex") {
        base_url.to_string()
    } else {
        format!("{base_url}/codex")
    }
}

fn openai_codex_responses_url(base_url: &str) -> String {
    format!("{}/responses", openai_codex_api_base_url(base_url))
}

fn openai_codex_responses_compact_url(base_url: &str) -> String {
    format!("{}/responses/compact", openai_codex_api_base_url(base_url))
}

async fn send_openai_responses_for_contract(
    contract: OpenAiResponsesTransportContract,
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
    let parsed = match contract {
        OpenAiResponsesTransportContract::StandardJson => {
            send_openai_responses_request(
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
            )
            .await
        }
        OpenAiResponsesTransportContract::CodexStreaming
        | OpenAiResponsesTransportContract::DeepSeekStreaming => {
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
    }?;
    Ok(parsed.with_internal_tool_names(contract))
}

#[derive(Debug)]
pub struct ParsedOpenAiResponse {
    pub served_service_tier: Option<String>,
    pub response: ProviderTurnResponse,
    pub response_id: Option<String>,
    pub output_items: Vec<Value>,
    pub transport_timeline: Option<ProviderTransportTimeline>,
}

impl OpenAiProvider {
    pub fn from_runtime_config_with_compaction_policy_and_context_window(
        provider_config: &ProviderRuntimeConfig,
        model: &str,
        max_output_tokens: u32,
        context_window_tokens: Option<usize>,
        trace_home_dir: &Path,
        compaction_policy: OpenAiCompactionPolicy,
        holon_version: &'static str,
    ) -> Result<Self> {
        let http = ProviderHttpClient::from_runtime_config(provider_config)?;
        let auth =
            OpenAiBearerAuth::from_runtime_config(provider_config, build_oauth_http_client()?)?;
        Ok(Self {
            http,
            provider_id: provider_config.id.as_str().to_string(),
            route_provider: provider_config.route_provider.as_str().to_string(),
            route_endpoint: provider_config.route_endpoint.as_str().to_string(),
            request_headers: ProviderRequestHeaders::new(provider_config, holon_version),
            base_url: provider_config.base_url.trim_end_matches('/').to_string(),
            auth,
            quota_identity: ProviderQuotaIdentity::for_api_credential(provider_config),
            model: model.to_string(),
            max_output_tokens,
            context_window_tokens,
            reasoning_effort: provider_config.reasoning_effort.clone(),
            service_tier: None,
            endpoint_contract: if provider_config.route_provider.as_str() == "deepseek"
                && provider_config.route_endpoint.as_str() == "responses"
            {
                OpenAiResponsesEndpointContract {
                    transport: OpenAiResponsesTransportContract::DeepSeekStreaming,
                    continuation: OpenAiResponsesContinuationContract::FullHistoryOnly,
                    remote_compaction: OpenAiResponsesRemoteCompactionContract::Unsupported,
                }
            } else if (provider_config.route_provider.as_str() == "tencent-tokenhub"
                && provider_config.route_endpoint.as_str() == "responses")
                || (provider_config.route_provider.as_str() == "xiaomi"
                    && matches!(
                        provider_config.route_endpoint.as_str(),
                        "default" | "token-plan"
                    ))
            {
                // These compatibility contracts require full history and no remote compaction.
                OpenAiResponsesEndpointContract {
                    transport: OpenAiResponsesTransportContract::StandardJson,
                    continuation: OpenAiResponsesContinuationContract::FullHistoryOnly,
                    remote_compaction: OpenAiResponsesRemoteCompactionContract::Unsupported,
                }
            } else if provider_config.id.as_str() == "xai" {
                OpenAiResponsesEndpointContract {
                    transport: OpenAiResponsesTransportContract::StandardJson,
                    continuation: OpenAiResponsesContinuationContract::StoreResponsesAndOmitInstructionsWithPreviousResponseId,
                    remote_compaction: OpenAiResponsesRemoteCompactionContract::Supported,
                }
            } else {
                OpenAiResponsesEndpointContract {
                    transport: OpenAiResponsesTransportContract::StandardJson,
                    continuation: OpenAiResponsesContinuationContract::Standard,
                    remote_compaction: OpenAiResponsesRemoteCompactionContract::Supported,
                }
            },
            builtin_web_search: provider_config.builtin_web_search.clone(),
            compaction_policy,
            trace_home_dir: trace_home_dir.to_path_buf(),
            continuation: Arc::new(Mutex::new(OpenAiContinuationState::default())),
        })
    }

    async fn resolve_auth_headers(
        &self,
        session: Option<&crate::provider::ProviderSessionId>,
    ) -> Result<Vec<(&str, String)>> {
        self.request_headers
            .compose(self.auth.resolve_auth_headers().await?, session)
    }

    async fn refresh_auth_headers_after_failure(
        &self,
        error: &anyhow::Error,
        session: Option<&crate::provider::ProviderSessionId>,
    ) -> Result<Option<Vec<(&str, String)>>> {
        if !is_openai_codex_auth_status_error(error) {
            return Ok(None);
        }
        self.auth
            .refresh_auth_headers()
            .await?
            .map(|headers| self.request_headers.compose(headers, session))
            .transpose()
    }
}

impl OpenAiChatCompletionsProvider {
    fn full_wire_body(&self, request: &ProviderTurnRequest) -> Result<Value> {
        self.request_headers
            .require_session(request.provider_session_id.as_ref())?;
        let (messages, tools) = build_chat_completion_parts(request, ToolSchemaContract::Relaxed)?;
        Ok(self.transport.request_body(
            messages,
            tools,
            request
                .prompt_frame
                .cache
                .as_ref()
                .map(|cache| cache.prompt_cache_key.as_str()),
        ))
    }

    pub fn from_resolved_runtime_config_with_context_window(
        provider_config: &ProviderRuntimeConfig,
        model: &str,
        resolved_max_output_tokens: u32,
        context_window_tokens: Option<usize>,
        trace_home_dir: &Path,
        holon_version: &'static str,
    ) -> Result<Self> {
        let http = ProviderHttpClient::from_runtime_config(provider_config)?;
        let client = http.initial_client();
        let oauth_profile = matches!(
            (provider_config.auth.source, provider_config.auth.kind),
            (CredentialSource::AuthProfile, CredentialKind::OAuth)
        );
        // A credential profile may hold a Holon OAuth material document or an
        // opaque token written before OAuth profiles existed. Only the
        // material document can be refreshed, so the opaque form keeps its
        // previous bearer-token behaviour.
        let oauth_material = oauth_profile
            .then(|| provider_config.credential.clone())
            .flatten();
        let oauth_backed = if let Some(material) = oauth_material.as_deref() {
            let profile = provider_config
                .auth
                .profile
                .as_deref()
                .unwrap_or_else(|| provider_config.id.as_str());
            oauth_profile_material_credential(material, profile)?.is_some()
        } else {
            false
        };
        let api_key = match (provider_config.auth.source, provider_config.auth.kind) {
            (CredentialSource::None, CredentialKind::None) => None,
            (CredentialSource::AuthProfile, CredentialKind::OAuth) if oauth_backed => None,
            _ => Some(
                provider_config
                    .credential
                    .clone()
                    .filter(|value| !value.trim().is_empty())
                    .ok_or_else(|| {
                        let credential_name = provider_config
                            .auth
                            .env
                            .as_deref()
                            .or(provider_config.auth.profile.as_deref())
                            .or(provider_config.auth.external.as_deref())
                            .unwrap_or("configured credential");
                        anyhow::anyhow!("missing {credential_name}")
                    })?,
            ),
        };
        let auth = if oauth_backed {
            Some(OpenAiBearerAuth::from_runtime_config(
                provider_config,
                build_oauth_http_client()?,
            )?)
        } else {
            None
        };
        Ok(Self {
            http,
            transport: ChatProvider::new(
                client,
                ChatCompletionsConfig {
                    base_url: provider_config.base_url.clone(),
                    api_key,
                    // The route provider identifies the endpoint shape; the
                    // display id may be a plan alias.
                    provider: Some(provider_config.route_provider.as_str().to_string()),
                    model: model.to_string(),
                    max_output_tokens: resolved_max_output_tokens,
                    context_window_tokens,
                    reasoning_effort: provider_config.reasoning_effort.clone(),
                    max_output_tokens_parameter: output_limit_parameter(
                        provider_config.route_provider.as_str(),
                        provider_config.route_endpoint.as_str(),
                        model,
                    ),
                },
            ),
            provider_id: provider_config.id.as_str().to_string(),
            route_provider: provider_config.route_provider.as_str().to_string(),
            request_headers: ProviderRequestHeaders::new(provider_config, holon_version),
            auth,
            quota_identity: ProviderQuotaIdentity::for_api_credential(provider_config),
            trace_home_dir: trace_home_dir.to_path_buf(),
            continuation: Arc::new(Mutex::new(OpenAiContinuationState::default())),
            token_counter: chat::LlamaCppTokenCounter::new(),
        })
    }

    #[cfg(test)]
    pub(crate) fn with_token_count_timeout(mut self, timeout: std::time::Duration) -> Self {
        self.token_counter = chat::LlamaCppTokenCounter::with_timeout(timeout);
        self
    }

    /// Resolve the request headers, using the OAuth credential profile when
    /// the provider authenticates with one.
    async fn resolve_auth_headers(
        &self,
        session: Option<&crate::provider::ProviderSessionId>,
    ) -> Result<Vec<(&str, String)>> {
        let auth_headers = match self.auth.as_ref() {
            Some(auth) => auth.resolve_auth_headers().await?,
            None => self.transport.authorization_headers(),
        };
        Ok(self.request_headers.compose(auth_headers, session)?)
    }

    /// Force an OAuth refresh and rebuild the headers after an auth failure.
    ///
    /// Returns `None` when the provider does not use a Holon-managed OAuth
    /// profile or the failure was not an authentication failure, so the
    /// caller keeps the original error.
    async fn refresh_auth_headers_after_failure(
        &self,
        error: &anyhow::Error,
        session: Option<&crate::provider::ProviderSessionId>,
    ) -> Result<Option<Vec<(&str, String)>>> {
        let Some(auth) = self.auth.as_ref() else {
            return Ok(None);
        };
        if !error
            .downcast_ref::<ProviderTransportError>()
            .is_some_and(|error| {
                error.classification.kind == ProviderFailureKind::AuthError
                    && error.status == Some(401)
            })
        {
            return Ok(None);
        }
        let refreshed = auth.refresh_auth_headers().await?.ok_or_else(|| {
            anyhow::anyhow!(
                "provider {} rejected its OAuth credential and the refresh produced no new token",
                self.provider_id
            )
        })?;
        Ok(Some(self.request_headers.compose(refreshed, session)?))
    }
}

impl OpenAiProvider {
    fn plan_request(&self, request: &ProviderTurnRequest) -> Result<OpenAiRequestPlan> {
        let mut body = build_openai_responses_request(
            &self.model,
            self.max_output_tokens,
            request,
            self.endpoint_contract.transport,
            ToolSchemaContract::Relaxed,
            self.reasoning_effort.as_deref(),
            None,
        )?;
        apply_service_tier(&mut body, self.service_tier, false);
        let effective_output = effective_output_tokens(
            self.context_window_tokens,
            self.max_output_tokens,
            &body,
            &["max_output_tokens"],
        );
        if body.get("max_output_tokens").is_some() {
            body["max_output_tokens"] = Value::from(effective_output);
        }
        plan_openai_responses_request(
            body,
            request,
            &self.continuation,
            self.endpoint_contract.continuation
                != OpenAiResponsesContinuationContract::FullHistoryOnly,
            self.endpoint_contract.continuation,
        )
    }
}

#[async_trait]
impl AgentProvider for OpenAiProvider {
    fn transport_id(&self) -> Option<&'static str> {
        Some("openai_responses")
    }

    fn quota_identity(&self) -> Option<ProviderQuotaIdentity> {
        self.quota_identity.clone()
    }

    fn remote_compaction_window_state(
        &self,
        scope: &ContinuationScopeId,
    ) -> Option<crate::provider::RemoteCompactionWindowState> {
        if self.endpoint_contract.remote_compaction
            != OpenAiResponsesRemoteCompactionContract::Supported
        {
            return None;
        }
        let account_scope = self
            .quota_identity
            .as_ref()
            .map(|identity| identity.scope.as_str())
            .unwrap_or("");
        openai_window_remote_compaction_state(
            &self.continuation,
            scope,
            &self.route_provider,
            &openai_responses_compact_url(&self.base_url),
            &self.model,
            account_scope,
            self.compaction_policy,
        )
    }

    fn reset_remote_continuation_state(&self, scope: &ContinuationScopeId) {
        invalidate_openai_continuation(&self.continuation, Some(scope));
    }

    fn preview_context_retry(
        &self,
        previous: &ProviderTurnRequest,
        candidate: &ProviderTurnRequest,
    ) -> Option<ContextRetryPreview> {
        if self.context_window_tokens.is_none()
            || !matches!(
                self.endpoint_contract.transport,
                OpenAiResponsesTransportContract::StandardJson
                    | OpenAiResponsesTransportContract::CodexStreaming
            )
        {
            return None;
        }
        for request in [previous, candidate] {
            self.request_headers
                .require_session(request.provider_session_id.as_ref())
                .ok()?;
        }
        let full_body = |request| {
            let plan = self.plan_request(request).ok()?;
            // A small delta cannot establish how much server-side context fits.
            if plan.body.get("previous_response_id").is_some() || plan.replay_loss_reason.is_some()
            {
                return None;
            }
            Some(plan.body)
        };
        preview_context_retry(
            self.context_window_tokens,
            self.max_output_tokens,
            &full_body(previous)?,
            &full_body(candidate)?,
            &["max_output_tokens"],
        )
    }

    async fn complete_turn(&self, request: ProviderTurnRequest) -> Result<ProviderTurnResponse> {
        self.request_headers
            .require_session(request.provider_session_id.as_ref())?;
        async {
            let mut plan = self.plan_request(&request)?;
            let mut sent_diagnostics = plan.diagnostics.clone();
            let model_ref = format!(
                "{}@{}/{}",
                self.route_provider, self.route_endpoint, self.model
            );
            sent_diagnostics.provider_id = Some(self.route_provider.clone());
            sent_diagnostics.provider_model_ref = Some(model_ref.clone());
            sent_diagnostics.provider_transport = Some("openai_responses".into());
            sent_diagnostics.endpoint_dialect = Some(self.route_endpoint.clone());
            sent_diagnostics.streaming = Some(
                self.endpoint_contract.transport != OpenAiResponsesTransportContract::StandardJson,
            );
            sent_diagnostics.reasoning_effort = self.reasoning_effort.clone();
            let plan_scope = plan.scope.clone();
            let plan_request_shape = plan.request_shape.clone();
            let mut headers = self
                .resolve_auth_headers(request.provider_session_id.as_ref())
                .await?;
            let trace = ProviderHttpTrace::from_env(self.trace_home_dir.clone());
            let (client, timeouts) = self.http.for_request()?;
            let account_scope = self
                .quota_identity
                .as_ref()
                .map(|identity| identity.scope.as_str())
                .unwrap_or("");
            if self.endpoint_contract.remote_compaction
                == OpenAiResponsesRemoteCompactionContract::Supported
            {
                if let Some(remote_compaction) = maybe_compact_openai_request_plan(
                    &self.continuation,
                    &mut plan,
                    self.compaction_policy,
                    &client,
                    openai_responses_compact_url(&self.base_url),
                    headers.clone(),
                    timeouts,
                    trace.as_ref(),
                    request_agent_id(&request),
                    &self.route_provider,
                    &model_ref,
                    &self.model,
                    account_scope,
                    request.dispatch_guard.as_deref(),
                )
                .await?
                {
                    sent_diagnostics.openai_remote_compaction = Some(remote_compaction);
                    sent_diagnostics.request_lowering_mode =
                        plan.diagnostics.request_lowering_mode.clone();
                }
            }
            sent_diagnostics.stable_prefix = Some(openai_stable_prefix_diagnostics(
                &plan.body,
                &plan.request_shape.wire_shape,
                &plan.provider_input,
                &sent_diagnostics,
            ));
            let mut final_provider_input = plan.provider_input.clone();
            let mut final_replay_loss_reason = plan.replay_loss_reason.clone();
            // A continuation-form dispatch with a prepared lossless replay is not
            // candidate-fatal on contract rejection: the adapter corrects the
            // form and resends the same inference in this turn. Tell the guard
            // before the send so the rejection cannot cool down or consume the
            // candidate ahead of that replay.
            if self.endpoint_contract.transport == OpenAiResponsesTransportContract::StandardJson
                && plan.body.get("previous_response_id").is_some()
                && plan.fallback_replay.is_some()
            {
                if let Some(guard) = request.dispatch_guard.as_deref() {
                    guard.declare_adapter_correctable_dispatch();
                }
            }
            // An authenticated dispatch backed by a refreshable credential
            // profile is not candidate-fatal on auth rejection: the adapter
            // forces a token refresh and resends the same inference in this
            // turn. Tell the guard before the send so the rejection cannot cool
            // down or consume the candidate ahead of that resend.
            if self.auth.can_refresh_auth_headers() {
                if let Some(guard) = request.dispatch_guard.as_deref() {
                    guard.declare_auth_refreshable_dispatch();
                }
            }
            let parsed = match send_openai_responses_for_contract(
                self.endpoint_contract.transport,
                &client,
                openai_responses_url(&self.base_url),
                plan.body.clone(),
                headers.clone(),
                timeouts,
                trace.as_ref(),
                request_agent_id(&request),
                &self.route_provider,
                &model_ref,
                request.dispatch_guard.as_deref(),
            )
            .await
            {
                Ok(parsed) => parsed,
                Err(error) => {
                    let retried = if let Some(refreshed_headers) = self
                        .refresh_auth_headers_after_failure(
                            &error,
                            request.provider_session_id.as_ref(),
                        )
                        .await?
                    {
                        headers = refreshed_headers;
                        send_openai_responses_for_contract(
                            self.endpoint_contract.transport,
                            &client,
                            openai_responses_url(&self.base_url),
                            plan.body.clone(),
                            headers.clone(),
                            timeouts,
                            trace.as_ref(),
                            request_agent_id(&request),
                            &self.route_provider,
                            &model_ref,
                            request.dispatch_guard.as_deref(),
                        )
                        .await
                    } else {
                        Err(error)
                    };
                    match retried {
                        Ok(parsed) => parsed,
                        Err(error)
                            if self.endpoint_contract.transport
                                == OpenAiResponsesTransportContract::StandardJson =>
                        {
                            match retry_openai_responses_with_lossless_replay(
                                &client,
                                openai_responses_url(&self.base_url),
                                &plan,
                                headers.clone(),
                                timeouts,
                                trace.as_ref(),
                                request_agent_id(&request),
                                error,
                                &mut sent_diagnostics,
                                &mut final_provider_input,
                                &mut final_replay_loss_reason,
                                &self.route_provider,
                                &model_ref,
                                request.dispatch_guard.as_deref(),
                            )
                            .await
                            {
                                Ok(parsed) => parsed,
                                Err(error) => {
                                    invalidate_openai_continuation_after_failure(
                                        &self.continuation,
                                        plan.scope.as_ref(),
                                        &error,
                                    );
                                    return Err(error);
                                }
                            }
                        }
                        Err(error) => {
                            invalidate_openai_continuation_after_failure(
                                &self.continuation,
                                plan.scope.as_ref(),
                                &error,
                            );
                            return Err(error);
                        }
                    }
                }
            };
            update_openai_continuation(
                &self.continuation,
                plan_scope.clone(),
                plan_request_shape.clone(),
                plan.append_match_input,
                final_provider_input,
                final_replay_loss_reason,
                &parsed,
            )?;
            if let Some(remote_compaction) = sent_diagnostics.openai_remote_compaction.as_mut() {
                if remote_compaction.status == "compacted" {
                    let observed = parsed
                        .response
                        .normalized_token_usage
                        .as_ref()
                        .map(|usage| usage.prompt_total())
                        .filter(|tokens| *tokens > 0)
                        .or_else(|| {
                            (parsed.response.input_tokens > 0)
                                .then_some(parsed.response.input_tokens)
                        });
                    if let Some(tokens) = observed {
                        remote_compaction.remote_window_effective_tokens = Some(tokens);
                    }
                }
            }
            if self.endpoint_contract.remote_compaction
                == OpenAiResponsesRemoteCompactionContract::Supported
                && sent_diagnostics.openai_remote_compaction.is_none()
            {
                sent_diagnostics.openai_remote_compaction = maybe_compact_openai_provider_window(
                    &self.continuation,
                    plan_scope.as_ref(),
                    &plan_request_shape,
                    self.compaction_policy,
                    &client,
                    openai_responses_compact_url(&self.base_url),
                    headers,
                    timeouts,
                    trace.as_ref(),
                    request_agent_id(&request),
                    &self.route_provider,
                    &model_ref,
                    &self.model,
                    account_scope,
                    request.dispatch_guard.as_deref(),
                )
                .await
                .or_else(|error| {
                    // Optional IO must not discard an already usable response.
                    if error.is::<super::http::DispatchGuardRejected>() {
                        Ok(None)
                    } else {
                        Err(error)
                    }
                })?;
            }
            if self.service_tier.is_some() || parsed.served_service_tier.is_some() {
                let controls = sent_diagnostics
                    .openai_request_controls
                    .get_or_insert_with(Default::default);
                controls.service_tier = self
                    .service_tier
                    .map(|tier| service_tier_wire_value(tier).to_string());
                controls.served_service_tier = parsed.served_service_tier.clone();
            }
            sent_diagnostics.transport_timeline = parsed.transport_timeline.clone();
            Ok(parsed.response.with_request_diagnostics(sent_diagnostics))
        }
        .await
    }

    async fn generate_image(
        &self,
        request: ProviderGenerateImageRequest,
    ) -> Result<ProviderGenerateImageResponse> {
        self.request_headers.require_session(None)?;
        let dialect = openai_images_dialect(&self.route_provider, &self.base_url);
        let body = build_images_request(dialect, &self.model, &request)?;
        let mut headers = self.resolve_auth_headers(None).await?;
        let trace = ProviderHttpTrace::from_env(self.trace_home_dir.clone());
        let (client, timeouts) = self.http.for_request()?;
        let images = match send_openai_images_request(
            &client,
            openai_images_generations_url(&self.base_url),
            &body,
            headers.clone(),
            &self.provider_id,
            timeouts,
            trace.as_ref(),
            None,
        )
        .await
        {
            Ok(images) => images,
            Err(error) => {
                let Some(refreshed_headers) = self
                    .refresh_auth_headers_after_failure(&error, None)
                    .await?
                else {
                    return Err(error);
                };
                headers = refreshed_headers;
                send_openai_images_request(
                    &client,
                    openai_images_generations_url(&self.base_url),
                    &body,
                    headers,
                    &self.provider_id,
                    timeouts,
                    trace.as_ref(),
                    None,
                )
                .await?
            }
        };
        Ok(ProviderGenerateImageResponse {
            provider: self.provider_id.clone(),
            model: self.model.clone(),
            images,
        })
    }

    #[cfg(any(test, feature = "runtime-tests"))]
    fn configured_model_refs(&self) -> Vec<String> {
        vec![format!("openai/{}", self.model)]
    }

    fn prompt_capabilities(&self) -> Vec<crate::provider::ProviderPromptCapability> {
        vec![
            crate::provider::ProviderPromptCapability::FullRequestOnly,
            crate::provider::ProviderPromptCapability::PromptCacheKey,
            crate::provider::ProviderPromptCapability::IncrementalResponses,
        ]
    }

    fn supports_freeform_grammar_tools(&self) -> bool {
        true
    }

    fn builtin_web_search(&self) -> Option<ProviderBuiltinWebSearchCapability> {
        let config = self.builtin_web_search.as_ref()?;
        Some(ProviderBuiltinWebSearchCapability {
            kind: config.kind,
            provider_id: self.provider_id.clone(),
            provider_model_ref: format!("{}/{}", self.provider_id, self.model),
            provider_transport: "openai_responses".into(),
            provider_base_url: self.base_url.clone(),
            advertised_tool_type: config.advertised_tool_type.clone(),
            backend_kind: config.backend_kind.clone(),
        })
    }

    async fn probe_builtin_web_search(
        &self,
        request: ProviderNativeWebSearchRequest,
    ) -> Result<()> {
        self.request_headers.require_session(None)?;
        let probe_request = builtin_web_search_probe_turn_request(request);
        let body = build_openai_responses_request(
            &self.model,
            16,
            &probe_request,
            OpenAiResponsesTransportContract::StandardJson,
            ToolSchemaContract::Relaxed,
            self.reasoning_effort.as_deref(),
            None,
        )?;
        let mut headers = self.resolve_auth_headers(None).await?;
        let trace = ProviderHttpTrace::from_env(self.trace_home_dir.clone());
        let (client, timeouts) = self.http.for_request()?;
        let model_ref = format!(
            "{}@{}/{}",
            self.route_provider, self.route_endpoint, self.model
        );
        match send_openai_responses_request(
            &client,
            openai_responses_url(&self.base_url),
            body.clone(),
            headers.clone(),
            timeouts,
            trace.as_ref(),
            None,
            &self.route_provider,
            &model_ref,
            None,
        )
        .await
        {
            Ok(_) => {}
            Err(error) => {
                let Some(refreshed_headers) = self
                    .refresh_auth_headers_after_failure(&error, None)
                    .await?
                else {
                    return Err(error);
                };
                headers = refreshed_headers;
                send_openai_responses_request(
                    &client,
                    openai_responses_url(&self.base_url),
                    body,
                    headers,
                    timeouts,
                    trace.as_ref(),
                    None,
                    &self.route_provider,
                    &model_ref,
                    None,
                )
                .await?;
            }
        }
        Ok(())
    }

    async fn native_web_search(
        &self,
        request: ProviderNativeWebSearchRequest,
        query: &str,
    ) -> std::result::Result<ProviderNativeSearchOutcome, ProviderNativeSearchFailure> {
        self.request_headers
            .require_session(None)
            .map_err(native_search_transport_failure)?;
        let body = build_openai_responses_request(
            &self.model,
            NATIVE_SEARCH_MAX_OUTPUT_TOKENS,
            &native_web_search_turn_request(request, query),
            OpenAiResponsesTransportContract::StandardJson,
            ToolSchemaContract::Relaxed,
            self.reasoning_effort.as_deref(),
            None,
        )
        .map_err(native_search_transport_failure)?;
        let mut headers = self
            .resolve_auth_headers(None)
            .await
            .map_err(native_search_transport_failure)?;
        let trace = ProviderHttpTrace::from_env(self.trace_home_dir.clone());
        let (client, timeouts) = self
            .http
            .for_request()
            .map_err(native_search_transport_failure)?;
        let model_ref = format!(
            "{}@{}/{}",
            self.route_provider, self.route_endpoint, self.model
        );
        let parsed = match send_native_web_search_request(
            &client,
            openai_responses_url(&self.base_url),
            body.clone(),
            headers.clone(),
            timeouts,
            trace.as_ref(),
            None,
            &self.route_provider,
            &model_ref,
            None,
        )
        .await
        {
            Ok(parsed) => parsed,
            Err(error) => {
                let Some(refreshed_headers) = self
                    .refresh_auth_headers_after_failure(&error, None)
                    .await
                    .map_err(native_search_transport_failure)?
                else {
                    return Err(native_search_transport_failure(error));
                };
                headers = refreshed_headers;
                send_native_web_search_request(
                    &client,
                    openai_responses_url(&self.base_url),
                    body,
                    headers,
                    timeouts,
                    trace.as_ref(),
                    None,
                    &self.route_provider,
                    &model_ref,
                    None,
                )
                .await
                .map_err(native_search_transport_failure)?
            }
        };
        Ok(parse_native_web_search_output(&parsed.output_items))
    }
}

const NATIVE_SEARCH_MAX_OUTPUT_TOKENS: u32 = 256;

/// Map transport failures of standalone native web search onto the WebSearch
/// error-kind vocabulary. The message is sanitized like other provider error
/// surfaces: credential-shaped tokens and endpoint URLs are redacted before
/// the text reaches WebSearch diagnostics.
pub(in super::super) fn native_search_transport_failure(
    error: anyhow::Error,
) -> crate::provider::ProviderNativeSearchFailure {
    let message = crate::provider::retry::sanitized_provider_error(&error)
        .map(|detail| format!("native web search request failed: {detail}"))
        .unwrap_or_else(|| "native web search request failed".to_string());
    if let Some(transport) = error.downcast_ref::<crate::provider::retry::ProviderTransportError>()
    {
        let error_kind = match &transport.classification.kind {
            ProviderFailureKind::AuthError
            | ProviderFailureKind::PaymentRequired
            | ProviderFailureKind::CredentialRefreshBusy => "provider_unavailable",
            ProviderFailureKind::RateLimited => "rate_limited",
            ProviderFailureKind::Timeout => "timeout",
            _ => "network_failed",
        };
        return crate::provider::ProviderNativeSearchFailure {
            error_kind,
            message,
        };
    }
    crate::provider::ProviderNativeSearchFailure {
        error_kind: "network_failed",
        message,
    }
}

impl OpenAiCodexProvider {
    fn plan_request(&self, request: &ProviderTurnRequest) -> Result<OpenAiRequestPlan> {
        let mut body = build_openai_responses_request(
            &self.model,
            self.max_output_tokens,
            request,
            OpenAiResponsesTransportContract::CodexStreaming,
            ToolSchemaContract::Relaxed,
            if self.supports_reasoning {
                self.reasoning_effort.as_deref()
            } else {
                None
            },
            self.verbosity,
        )?;
        apply_service_tier(&mut body, self.service_tier, true);
        let effective_output = effective_output_tokens(
            self.context_window_tokens,
            self.max_output_tokens,
            &body,
            &["max_output_tokens"],
        );
        if body.get("max_output_tokens").is_some() {
            body["max_output_tokens"] = Value::from(effective_output);
        }
        plan_openai_responses_request(
            body,
            request,
            &self.continuation,
            false,
            OpenAiResponsesContinuationContract::Standard,
        )
    }
}

#[async_trait]
impl AgentProvider for OpenAiCodexProvider {
    fn transport_id(&self) -> Option<&'static str> {
        Some("openai_responses")
    }

    fn quota_identity(&self) -> Option<ProviderQuotaIdentity> {
        Some(self.quota_identity.clone())
    }

    fn remote_compaction_window_state(
        &self,
        scope: &ContinuationScopeId,
    ) -> Option<crate::provider::RemoteCompactionWindowState> {
        openai_window_remote_compaction_state(
            &self.continuation,
            scope,
            "openai-codex",
            &openai_codex_responses_compact_url(&self.base_url),
            &self.model,
            &self.quota_identity.scope,
            self.compaction_policy,
        )
    }

    fn reset_remote_continuation_state(&self, scope: &ContinuationScopeId) {
        invalidate_openai_continuation(&self.continuation, Some(scope));
    }

    fn preview_context_retry(
        &self,
        previous: &ProviderTurnRequest,
        candidate: &ProviderTurnRequest,
    ) -> Option<ContextRetryPreview> {
        if self.context_window_tokens.is_none() {
            return None;
        }
        for request in [previous, candidate] {
            self.request_headers
                .require_session(request.provider_session_id.as_ref())
                .ok()?;
        }
        let full_body = |request| {
            let plan = self.plan_request(request).ok()?;
            if plan.body.get("previous_response_id").is_some() || plan.replay_loss_reason.is_some()
            {
                return None;
            }
            Some(plan.body)
        };
        preview_context_retry(
            self.context_window_tokens,
            self.max_output_tokens,
            &full_body(previous)?,
            &full_body(candidate)?,
            &["max_output_tokens"],
        )
    }

    async fn complete_turn(&self, request: ProviderTurnRequest) -> Result<ProviderTurnResponse> {
        self.request_headers
            .require_session(request.provider_session_id.as_ref())?;
        let model_ref = format!("{}/{}", self.provider_id, self.model);
        let credential = self
            .resolve_fresh_credential()
            .await
            .map_err(|error| openai_codex_credential_resolution_error(error, &model_ref, false))?;
        if let Some(expires_at) = credential.expires_at {
            if expires_at <= Utc::now() + chrono::Duration::seconds(60) {
                return Err(openai_codex_auth_error(
                    "credential_expired",
                    &model_ref,
                    vec![
                        format!(
                            "OpenAI Codex OAuth access token is expired: credential source {} expired at {}",
                            credential.source,
                            expires_at.to_rfc3339()
                        ),
                        "Run Holon onboarding login for openai-codex to configure or refresh Holon-managed OAuth, or run `codex login` if intentionally using external CLI credentials.".into(),
                    ],
                    "OpenAI Codex authentication failed: OAuth access token is expired. Run Holon onboarding login for openai-codex again, or run `codex login` if intentionally using external CLI credentials.",
                ));
            }
        }
        let mut plan = self.plan_request(&request)?;
        let mut sent_diagnostics = plan.diagnostics.clone();
        let plan_scope = plan.scope.clone();
        let plan_request_shape = plan.request_shape.clone();
        let mut credential = credential;
        let mut quota_identity =
            ProviderQuotaIdentity::exact("codex-account", &credential.account_id)
                .unwrap_or_else(|| self.quota_identity.clone());
        let mut headers = self.request_headers.compose(
            openai_codex_conversation_headers(
                &credential,
                &self.originator,
                self.request_headers.holon_version,
                request_agent_id(&request),
                plan_scope.as_ref(),
            ),
            request.provider_session_id.as_ref(),
        )?;
        headers.extend(openai_codex_routing_hint(&self.model, self.service_tier));
        let trace = ProviderHttpTrace::from_env(self.trace_home_dir.clone());
        let (client, timeouts) = self.http.for_request()?;
        if let Some(remote_compaction) = maybe_compact_openai_request_plan(
            &self.continuation,
            &mut plan,
            self.compaction_policy,
            &client,
            openai_codex_responses_compact_url(&self.base_url),
            headers.clone(),
            timeouts,
            trace.as_ref(),
            request_agent_id(&request),
            "openai-codex",
            &model_ref,
            &self.model,
            &self.quota_identity.scope,
            request.dispatch_guard.as_deref(),
        )
        .await?
        {
            sent_diagnostics.openai_remote_compaction = Some(remote_compaction);
            sent_diagnostics.request_lowering_mode = plan.diagnostics.request_lowering_mode.clone();
        }
        sent_diagnostics.stable_prefix = Some(openai_stable_prefix_diagnostics(
            &plan.body,
            &plan.request_shape.wire_shape,
            &plan.provider_input,
            &sent_diagnostics,
        ));
        let parsed = match send_openai_responses_streaming_request_ref(
            &client,
            openai_codex_responses_url(&self.base_url),
            &plan.body,
            headers.clone(),
            timeouts,
            trace.as_ref(),
            request_agent_id(&request),
            "openai-codex",
            &model_ref,
            request.dispatch_guard.as_deref(),
        )
        .await
        {
            Ok(parsed) => parsed,
            Err(error) => {
                let error = set_provider_transport_quota_identity(error, quota_identity.clone());
                if is_openai_codex_auth_status_error(&error) {
                    if let Some(refreshed) =
                        self.refresh_after_auth_failure(&credential).await.map_err(|refresh_error| {
                            invalidate_openai_continuation(&self.continuation, plan.scope.as_ref());
                            openai_codex_credential_resolution_error(refresh_error, &model_ref, false)
                                .context("OpenAI Codex authentication failed and Holon-managed OAuth refresh did not recover it")
                        })?
                    {
                        credential = refreshed;
                        quota_identity =
                            ProviderQuotaIdentity::exact("codex-account", &credential.account_id)
                                .unwrap_or_else(|| self.quota_identity.clone());
                        headers = self.request_headers.compose(openai_codex_conversation_headers(
                            &credential,
                            &self.originator,
            self.request_headers.holon_version,
                            request_agent_id(&request),
                            plan_scope.as_ref(),
                        ), request.provider_session_id.as_ref())?;
                        headers.extend(openai_codex_routing_hint(&self.model, self.service_tier));
                        match send_openai_responses_streaming_request_ref(
                            &client,
                            openai_codex_responses_url(&self.base_url),
                            &plan.body,
                            headers.clone(),
                            timeouts,
                            trace.as_ref(),
                            request_agent_id(&request),
                            "openai-codex",
                            &model_ref,
                            request.dispatch_guard.as_deref(),
                        )
                        .await
                        {
                            Ok(parsed) => parsed,
                            Err(retry_error) => {
                                invalidate_openai_continuation_after_failure(&self.continuation, plan.scope.as_ref(), &retry_error);
                                return Err(set_provider_transport_quota_identity(
                                    retry_error,
                                    quota_identity.clone(),
                                ));
                            }
                        }
                    } else {
                        invalidate_openai_continuation_after_failure(&self.continuation, plan.scope.as_ref(), &error);
                        return Err(error);
                    }
                } else {
                    invalidate_openai_continuation_after_failure(
                        &self.continuation,
                        plan.scope.as_ref(),
                        &error,
                    );
                    return Err(error);
                }
            }
        };
        update_openai_continuation(
            &self.continuation,
            plan_scope.clone(),
            plan_request_shape.clone(),
            plan.append_match_input,
            plan.provider_input,
            plan.replay_loss_reason,
            &parsed,
        )?;
        if let Some(remote_compaction) = sent_diagnostics.openai_remote_compaction.as_mut() {
            if remote_compaction.status == "compacted" {
                let observed = parsed
                    .response
                    .normalized_token_usage
                    .as_ref()
                    .map(|usage| usage.prompt_total())
                    .filter(|tokens| *tokens > 0)
                    .or_else(|| {
                        (parsed.response.input_tokens > 0).then_some(parsed.response.input_tokens)
                    });
                if let Some(tokens) = observed {
                    remote_compaction.remote_window_effective_tokens = Some(tokens);
                }
            }
        }
        if sent_diagnostics.openai_remote_compaction.is_none() {
            sent_diagnostics.openai_remote_compaction = maybe_compact_openai_provider_window(
                &self.continuation,
                plan_scope.as_ref(),
                &plan_request_shape,
                self.compaction_policy,
                &client,
                openai_codex_responses_compact_url(&self.base_url),
                headers,
                timeouts,
                trace.as_ref(),
                request_agent_id(&request),
                "openai-codex",
                &model_ref,
                &self.model,
                &self.quota_identity.scope,
                request.dispatch_guard.as_deref(),
            )
            .await
            .or_else(|error| {
                if error.is::<super::http::DispatchGuardRejected>() {
                    Ok(None)
                } else {
                    Err(error)
                }
            })?;
        }
        if self.service_tier.is_some() || parsed.served_service_tier.is_some() {
            let controls = sent_diagnostics
                .openai_request_controls
                .get_or_insert_with(Default::default);
            controls.service_tier = self
                .service_tier
                .map(|tier| service_tier_wire_value(tier).to_string());
            controls.served_service_tier = parsed.served_service_tier.clone();
        }
        sent_diagnostics.transport_timeline = parsed.transport_timeline.clone();
        Ok(parsed.response.with_request_diagnostics(sent_diagnostics))
    }

    async fn generate_image(
        &self,
        request: ProviderGenerateImageRequest,
    ) -> Result<ProviderGenerateImageResponse> {
        self.request_headers.require_session(None)?;
        let model_ref = format!("{}/{}", self.provider_id, self.model);
        let credential = self
            .resolve_fresh_credential()
            .await
            .map_err(|error| openai_codex_credential_resolution_error(error, &model_ref, true))?;
        if let Some(expires_at) = credential.expires_at {
            if expires_at <= Utc::now() + chrono::Duration::seconds(60) {
                return Err(openai_codex_auth_error(
                    "credential_expired",
                    &model_ref,
                    vec![
                        format!(
                            "OpenAI Codex OAuth access token is expired: credential source {} expired at {}",
                            credential.source,
                            expires_at.to_rfc3339()
                        ),
                        "Run Holon onboarding login for openai-codex to configure or refresh Holon-managed OAuth, or run `codex login` if intentionally using external CLI credentials.".into(),
                    ],
                    "OpenAI Codex image generation authentication failed: OAuth access token is expired.",
                ));
            }
        }

        let body = build_openai_codex_image_generation_request(&self.model, &request);
        let trace = ProviderHttpTrace::from_env(self.trace_home_dir.clone());
        let mut credential = credential;
        let mut headers = self.request_headers.compose(
            openai_codex_headers(
                &credential,
                &self.originator,
                self.request_headers.holon_version,
            ),
            None,
        )?;
        let (client, timeouts) = self.http.for_request()?;
        let images = match send_openai_codex_image_generation_request(
            &client,
            openai_codex_responses_url(&self.base_url),
            &body,
            headers.clone(),
            timeouts,
            trace.as_ref(),
            None,
        )
        .await
        {
            Ok(images) => images,
            Err(error) => {
                if is_openai_codex_auth_status_error(&error) {
                    if let Some(refreshed) = self.refresh_after_auth_failure(&credential).await.map_err(|refresh_error| {
                        openai_codex_credential_resolution_error(refresh_error, &model_ref, true)
                            .context("OpenAI Codex image generation authentication failed and Holon-managed OAuth refresh did not recover it")
                    })? {
                        credential = refreshed;
                        headers = self.request_headers.compose(openai_codex_headers(&credential, &self.originator, self.request_headers.holon_version), None)?;
                        send_openai_codex_image_generation_request(
                            &client,
                            openai_codex_responses_url(&self.base_url),
                            &body,
                            headers,
                            timeouts,
                            trace.as_ref(),
                            None,
                        )
                        .await?
                    } else {
                        return Err(error);
                    }
                } else {
                    return Err(error);
                }
            }
        };

        Ok(ProviderGenerateImageResponse {
            provider: self.provider_id.clone(),
            model: self.model.clone(),
            images,
        })
    }

    #[cfg(any(test, feature = "runtime-tests"))]
    fn configured_model_refs(&self) -> Vec<String> {
        vec![format!("openai-codex/{}", self.model)]
    }

    fn prompt_capabilities(&self) -> Vec<crate::provider::ProviderPromptCapability> {
        vec![
            crate::provider::ProviderPromptCapability::FullRequestOnly,
            crate::provider::ProviderPromptCapability::PromptCacheKey,
            crate::provider::ProviderPromptCapability::IncrementalResponses,
        ]
    }

    fn supports_freeform_grammar_tools(&self) -> bool {
        true
    }

    fn builtin_web_search(&self) -> Option<ProviderBuiltinWebSearchCapability> {
        let config = self.builtin_web_search.as_ref()?;
        Some(ProviderBuiltinWebSearchCapability {
            kind: config.kind,
            provider_id: self.provider_id.clone(),
            provider_model_ref: format!("{}/{}", self.provider_id, self.model),
            provider_transport: "openai_codex_responses".into(),
            provider_base_url: self.base_url.clone(),
            advertised_tool_type: config.advertised_tool_type.clone(),
            backend_kind: config.backend_kind.clone(),
        })
    }

    async fn probe_builtin_web_search(
        &self,
        request: ProviderNativeWebSearchRequest,
    ) -> Result<()> {
        self.request_headers.require_session(None)?;
        let credential = self.resolve_fresh_credential().await?;
        let probe_request = builtin_web_search_probe_turn_request(request);
        let body = build_openai_responses_request(
            &self.model,
            16,
            &probe_request,
            OpenAiResponsesTransportContract::CodexStreaming,
            ToolSchemaContract::Relaxed,
            if self.supports_reasoning {
                self.reasoning_effort.as_deref()
            } else {
                None
            },
            self.verbosity,
        )?;
        let headers = self.request_headers.compose(
            openai_codex_headers(
                &credential,
                &self.originator,
                self.request_headers.holon_version,
            ),
            None,
        )?;
        let trace = ProviderHttpTrace::from_env(self.trace_home_dir.clone());
        let (client, timeouts) = self.http.for_request()?;
        let model_ref = format!("openai-codex@default/{}", self.model);
        send_openai_responses_streaming_request(
            &client,
            openai_codex_responses_url(&self.base_url),
            body,
            headers,
            timeouts,
            trace.as_ref(),
            None,
            "openai-codex",
            &model_ref,
            None,
        )
        .await?;
        Ok(())
    }

    async fn native_web_search(
        &self,
        request: ProviderNativeWebSearchRequest,
        query: &str,
    ) -> std::result::Result<ProviderNativeSearchOutcome, ProviderNativeSearchFailure> {
        self.request_headers
            .require_session(None)
            .map_err(native_search_transport_failure)?;
        let credential = self
            .resolve_fresh_credential()
            .await
            .map_err(native_search_transport_failure)?;
        let body = build_openai_responses_request(
            &self.model,
            NATIVE_SEARCH_MAX_OUTPUT_TOKENS,
            &native_web_search_turn_request(request, query),
            OpenAiResponsesTransportContract::CodexStreaming,
            ToolSchemaContract::Relaxed,
            if self.supports_reasoning {
                self.reasoning_effort.as_deref()
            } else {
                None
            },
            self.verbosity,
        )
        .map_err(native_search_transport_failure)?;
        let headers = self
            .request_headers
            .compose(
                openai_codex_headers(
                    &credential,
                    &self.originator,
                    self.request_headers.holon_version,
                ),
                None,
            )
            .map_err(native_search_transport_failure)?;
        let trace = ProviderHttpTrace::from_env(self.trace_home_dir.clone());
        let (client, timeouts) = self
            .http
            .for_request()
            .map_err(native_search_transport_failure)?;
        let model_ref = format!("openai-codex@default/{}", self.model);
        let parsed = send_native_web_search_streaming_request(
            &client,
            openai_codex_responses_url(&self.base_url),
            body,
            headers,
            timeouts,
            trace.as_ref(),
            None,
            "openai-codex",
            &model_ref,
            None,
        )
        .await
        .map_err(native_search_transport_failure)?;
        Ok(parse_native_web_search_output(&parsed.output_items))
    }
}

#[async_trait]
impl AgentProvider for OpenAiChatCompletionsProvider {
    fn transport_id(&self) -> Option<&'static str> {
        Some("openai_chat")
    }

    fn quota_identity(&self) -> Option<ProviderQuotaIdentity> {
        self.quota_identity.clone()
    }

    fn preview_context_retry(
        &self,
        previous: &ProviderTurnRequest,
        candidate: &ProviderTurnRequest,
    ) -> Option<ContextRetryPreview> {
        // Chat Completions always sends the full request; continuation
        // planning records diagnostics but does not change the body.
        self.transport.preview_context_retry(
            &self.full_wire_body(previous).ok()?,
            &self.full_wire_body(candidate).ok()?,
        )
    }

    async fn count_request_input_tokens(
        &self,
        request: &ProviderTurnRequest,
    ) -> crate::provider::ProviderInputTokenCountOutcome {
        let Ok(full_body) = self.full_wire_body(request) else {
            return crate::provider::ProviderInputTokenCountOutcome::fallback(
                "request_lowering_failed",
            );
        };
        let headers = match self
            .resolve_auth_headers(request.provider_session_id.as_ref())
            .await
        {
            Ok(headers) => headers,
            Err(_) => {
                return crate::provider::ProviderInputTokenCountOutcome::fallback(
                    "auth_headers_unavailable",
                );
            }
        };
        self.token_counter
            .count_chat_request_tokens(
                &self.route_provider,
                self.transport.base_url(),
                &full_body,
                &[self.transport.max_output_tokens_parameter()],
                &headers,
                request.dispatch_guard.as_deref(),
            )
            .await
    }

    async fn complete_turn(&self, request: ProviderTurnRequest) -> Result<ProviderTurnResponse> {
        let full_body = self.full_wire_body(&request)?;
        let (mut body, plan) =
            plan_chat_completion_request(full_body, &request, &self.continuation)?;
        self.transport.apply_output_budget(&mut body);
        if let Some(budget) = self.transport.context_budget_overflow(&body) {
            let model_ref = format!("{}@default/{}", self.route_provider, self.transport.model());
            let url = crate::openai_chat::chat_completions_url(self.transport.base_url());
            return Err(chat_context_budget_overflow_error(
                &self.route_provider,
                &model_ref,
                &url,
                budget,
            ));
        }
        let mut sent_diagnostics = plan.diagnostics.clone();
        sent_diagnostics.reasoning_effort = self.transport.reasoning_effort().map(str::to_owned);
        let mut headers = self
            .resolve_auth_headers(request.provider_session_id.as_ref())
            .await?;
        let trace = ProviderHttpTrace::from_env(self.trace_home_dir.clone());
        let (client, timeouts) = self.http.for_request()?;

        // Send to /v1/chat/completions endpoint
        let result = match send_chat_completion_request_with_provider(
            &self.transport,
            &client,
            body.clone(),
            headers.clone(),
            timeouts,
            trace.as_ref(),
            request_agent_id(&request),
            request.dispatch_guard.as_deref(),
        )
        .await
        {
            Ok(parsed) => Ok(parsed),
            Err(error) => {
                // A rejected OAuth credential is recoverable in-turn:
                // force one refresh and replay the request once.
                if let Some(refreshed) = self
                    .refresh_auth_headers_after_failure(
                        &error,
                        request.provider_session_id.as_ref(),
                    )
                    .await?
                {
                    headers = refreshed;
                    send_chat_completion_request_with_provider(
                        &self.transport,
                        &client,
                        body.clone(),
                        headers.clone(),
                        timeouts,
                        trace.as_ref(),
                        request_agent_id(&request),
                        request.dispatch_guard.as_deref(),
                    )
                    .await
                } else {
                    Err(error)
                }
            }
        };
        let parsed = result.map_err(|mut error| {
            use crate::provider::retry::{
                allow_chat_output_truncation_retry, classify_provider_error,
            };
            invalidate_openai_continuation_after_failure(
                &self.continuation,
                plan.scope.as_ref(),
                &error,
            );
            if classify_provider_error(&error).kind == ProviderFailureKind::OutputTruncated
                && self.transport.output_truncation_retry_fits(&mut body)
            {
                allow_chat_output_truncation_retry(&mut error);
            }
            error
        })?;

        update_openai_continuation(
            &self.continuation,
            plan.scope,
            plan.request_shape,
            plan.append_match_input,
            plan.provider_input,
            plan.replay_loss_reason,
            &parsed,
        )?;

        if self.transport.service_tier().is_some() || parsed.served_service_tier.is_some() {
            let controls = sent_diagnostics
                .openai_request_controls
                .get_or_insert_with(Default::default);
            controls.service_tier = self.transport.service_tier().map(str::to_owned);
            controls.served_service_tier = parsed.served_service_tier.clone();
        }
        sent_diagnostics.transport_timeline = parsed.transport_timeline.clone();
        Ok(parsed.response.with_request_diagnostics(sent_diagnostics))
    }

    async fn generate_image(
        &self,
        request: ProviderGenerateImageRequest,
    ) -> Result<ProviderGenerateImageResponse> {
        self.request_headers.require_session(None)?;
        let dialect = openai_images_dialect(&self.route_provider, self.transport.base_url());
        let body = build_images_request(dialect, self.transport.model(), &request)?;
        let headers = self
            .request_headers
            .compose(self.transport.authorization_headers(), None)?;
        let trace = ProviderHttpTrace::from_env(self.trace_home_dir.clone());
        let (client, timeouts) = self.http.for_request()?;
        let images = send_openai_images_request(
            &client,
            openai_images_generations_url(self.transport.base_url()),
            &body,
            headers,
            &self.provider_id,
            timeouts,
            trace.as_ref(),
            None,
        )
        .await?;
        Ok(ProviderGenerateImageResponse {
            provider: self.provider_id.clone(),
            model: self.transport.model().to_owned(),
            images,
        })
    }

    #[cfg(any(test, feature = "runtime-tests"))]
    fn configured_model_refs(&self) -> Vec<String> {
        vec![format!("openai/{}", self.transport.model())]
    }

    fn prompt_capabilities(&self) -> Vec<crate::provider::ProviderPromptCapability> {
        vec![
            crate::provider::ProviderPromptCapability::FullRequestOnly,
            crate::provider::ProviderPromptCapability::PromptCacheKey,
        ]
    }
}

impl ProviderTurnResponse {
    fn with_request_diagnostics(mut self, diagnostics: ProviderRequestDiagnostics) -> Self {
        self.request_diagnostics = Some(diagnostics);
        self
    }
}

pub(in crate::provider::transports::openai) fn openai_stable_prefix_diagnostics(
    actual_body: &Value,
    stable_shape: &Value,
    provider_input: &[Value],
    diagnostics: &ProviderRequestDiagnostics,
) -> ProviderStablePrefixDiagnostics {
    let history_prefix_items = provider_input.len().saturating_sub(1);
    crate::provider::wire_fingerprint::stable_prefix_diagnostics(
        actual_body,
        stable_shape,
        &provider_input[..history_prefix_items],
        provider_input.len().saturating_sub(history_prefix_items),
        &json!({
            "provider_transport": diagnostics.provider_transport,
            "endpoint_dialect": diagnostics.endpoint_dialect,
            "request_lowering_mode": diagnostics.request_lowering_mode,
            "contract_version": 1,
        }),
    )
}

impl ParsedOpenAiResponse {
    fn with_provider_request_id(mut self, provider_request_id: Option<String>) -> Self {
        self.response.provider_request_id = provider_request_id;
        self
    }

    fn with_transport_timeline(mut self, transport_timeline: ProviderTransportTimeline) -> Self {
        self.transport_timeline = Some(transport_timeline);
        self
    }

    fn with_internal_tool_names(mut self, contract: OpenAiResponsesTransportContract) -> Self {
        for block in &mut self.response.blocks {
            if let ModelBlock::ToolUse { name, .. } = block {
                *name = contract.internal_tool_name(name).to_string();
            }
        }
        self
    }
}

fn chat_context_budget_overflow_error(
    route_provider: &str,
    model_ref: &str,
    url: &str,
    budget: crate::budget::ContextBudget,
) -> anyhow::Error {
    const SUGGESTION: &str =
        "reduce prompt/context or requested output tokens, or increase the provider context window";
    let required_tokens = budget.required_tokens();
    let diagnostics = ProviderTransportDiagnostics {
        stage: "request_preflight".to_string(),
        streaming: Some(false),
        response_stream_started: Some(false),
        provider: Some(route_provider.to_string()),
        model_ref: Some(model_ref.to_string()),
        url: Some(crate::provider::retry::sanitize_transport_url(url)),
        status: None,
        stream_read_error: None,
        stream_body_bytes_received: None,
        stream_chunk_count: None,
        sse_event_count: None,
        reqwest: None,
        context_budget: Some(crate::provider::ProviderContextBudgetDiagnostics {
            estimated_input_tokens: budget.estimated_input_tokens,
            estimated_text_tokens: budget.estimated_text_tokens,
            image_reserve_tokens: budget.image_reserve_tokens,
            image_count: budget.image_count,
            inline_image_base64_bytes: budget.inline_image_base64_bytes,
            estimated_inline_image_decoded_bytes: budget.estimated_inline_image_decoded_bytes,
            requested_output_tokens: budget.requested_output_tokens,
            safety_headroom_tokens: budget.safety_headroom_tokens,
            required_tokens,
            context_window_tokens: budget.context_window_tokens,
            overflow_tokens: budget.overflow_tokens(),
            suggestion: SUGGESTION.to_string(),
        }),
        http_trace: None,
        quota_identity: None,
        retry_after_not_before: None,
        throttle: None,
        source_chain: Vec::new(),
    };
    crate::provider::retry::provider_transport_error_with_code(
        ProviderFailureClassification {
            kind: ProviderFailureKind::ContractError,
            disposition: RetryDisposition::FailFast,
        },
        Some("context_length_exceeded"),
        None,
        Some(diagnostics),
        format!(
            "Chat Completions request exceeds the estimated context budget before dispatch (estimated_input_tokens={}, requested_output_tokens={}, safety_headroom_tokens={}, context_window_tokens={}, overflow_tokens={}); {SUGGESTION}",
            budget.estimated_input_tokens,
            budget.requested_output_tokens,
            budget.safety_headroom_tokens,
            budget.context_window_tokens,
            budget.overflow_tokens(),
        ),
    )
}

fn openai_codex_auth_error(
    stage: &str,
    model_ref: &str,
    source_chain: Vec<String>,
    message: &str,
) -> anyhow::Error {
    provider_transport_error(
        ProviderFailureClassification {
            kind: ProviderFailureKind::AuthError,
            disposition: RetryDisposition::FailFast,
        },
        None,
        Some(ProviderTransportDiagnostics {
            stage: stage.into(),
            streaming: None,
            response_stream_started: Some(false),
            provider: Some("openai-codex".into()),
            model_ref: Some(model_ref.into()),
            url: None,
            status: None,
            stream_read_error: None,
            stream_body_bytes_received: None,
            stream_chunk_count: None,
            sse_event_count: None,
            reqwest: None,
            context_budget: None,
            http_trace: None,
            quota_identity: None,
            retry_after_not_before: None,
            throttle: None,
            source_chain,
        }),
        message,
    )
}

pub fn openai_codex_credential_resolution_error(
    error: anyhow::Error,
    model_ref: &str,
    image_generation: bool,
) -> anyhow::Error {
    if error.downcast_ref::<ProviderTransportError>().is_some() {
        return error;
    }

    if image_generation {
        openai_codex_auth_error(
            "credential_resolution",
            model_ref,
            vec![
                error.to_string(),
                "OpenAI Codex image generation uses Codex OAuth credentials through the Responses image_generation tool.".into(),
            ],
            "OpenAI Codex image generation authentication failed: no usable OAuth credentials are available.",
        )
    } else {
        openai_codex_auth_error(
            "credential_resolution",
            model_ref,
            vec![
                error.to_string(),
                "OpenAI Codex can use a Holon-managed openai-codex credential profile or the external Codex CLI credential store. Holon may refresh its own profile, but only reads Codex CLI credentials and never overwrites them.".into(),
            ],
            "OpenAI Codex authentication failed: no Holon openai-codex credential profile or usable Codex CLI credentials are available.",
        )
    }
}

fn openai_codex_status_error_context(status: reqwest::StatusCode) -> &'static str {
    if matches!(
        status,
        reqwest::StatusCode::UNAUTHORIZED | reqwest::StatusCode::FORBIDDEN
    ) {
        "OpenAI Codex authentication failed; run Holon onboarding login for openai-codex again, or run `codex login` if intentionally using external CLI credentials."
    } else {
        "OpenAI-style streaming request failed"
    }
}

/// #4295: countable response content is non-blank text, reasoning, or a tool
/// call. Block sets without any of it (citations-only output, blank text left
/// after citation-sentinel stripping, empty reasoning text) must classify as
/// provider failures instead of settling as successful empty turns. Audit-only
/// provider blocks and redacted thinking payloads are not countable content.
pub(super) fn openai_blocks_have_countable_content(blocks: &[ModelBlock]) -> bool {
    blocks.iter().any(|block| match block {
        ModelBlock::Text { text }
        | ModelBlock::ReasoningText { text }
        | ModelBlock::Thinking { text, .. } => !text.trim().is_empty(),
        ModelBlock::ToolUse { .. } => true,
        _ => false,
    })
}

#[cfg(test)]
mod tests;

impl OpenAiProvider {
    pub fn with_service_tier(mut self, tier: Option<crate::config::ServiceTier>) -> Self {
        self.service_tier = tier;
        self
    }
}

impl OpenAiCodexProvider {
    pub fn with_service_tier(mut self, tier: Option<crate::config::ServiceTier>) -> Self {
        self.service_tier = tier;
        self
    }
}

impl OpenAiChatCompletionsProvider {
    pub fn with_service_tier(mut self, tier: Option<crate::config::ServiceTier>) -> Self {
        self.transport = self.transport.with_service_tier(tier);
        self
    }
}

/// OpenAI wire value for a service tier preference.
///
/// `Fast` predates `fast` on the wire and is still sent as `priority`; the
/// stored preference spelling lives in `ServiceTier::preference_value`.
pub(crate) fn service_tier_wire_value(tier: crate::config::ServiceTier) -> &'static str {
    match tier {
        crate::config::ServiceTier::Default => "default",
        crate::config::ServiceTier::Fast => "priority",
        crate::config::ServiceTier::Ultrafast => "ultrafast",
    }
}

fn apply_service_tier(
    body: &mut Value,
    tier: Option<crate::config::ServiceTier>,
    codex_standard: bool,
) {
    let Some(tier) = tier else {
        return;
    };
    match tier {
        // Fast is the Codex client contract even in standard mode.
        crate::config::ServiceTier::Fast => {
            body["service_tier"] = json!(service_tier_wire_value(tier));
        }
        // Codex Ultrafast is unverified, so standard mode omits the field
        // instead of sending a tier the backend does not confirm.
        crate::config::ServiceTier::Default | crate::config::ServiceTier::Ultrafast => {
            if !codex_standard {
                body["service_tier"] = json!(service_tier_wire_value(tier));
            }
        }
    }
}

#[cfg(test)]
mod service_tier_tests;
