#[doc(hidden)]
pub mod anthropic;
#[cfg(test)]
mod dispatch_guard_tests;
mod gemini;
mod http;
#[doc(hidden)]
pub mod openai;
mod timeouts;

use anyhow::{Context, Result};
use holon_domain::model_values::ProviderTimeoutsConfig;
use reqwest::Client;
use std::time::Duration;

use crate::config::ProviderRuntimeConfig;

pub use http::is_dispatch_guard_rejected;
use http::{read_error_response_body, send_provider_request, RequestDeadline};
#[cfg(any(test, feature = "runtime-tests"))]
use timeouts::http_timeouts;
use timeouts::{effective_route_timeouts, oauth_legacy_total_timeout, resolve_http_timeouts};
pub use timeouts::{HttpTimeoutEnv, HttpTimeouts};
#[cfg(any(test, feature = "runtime-tests"))]
pub use timeouts::{HTTP_TIMEOUTS_OVERRIDE, HTTP_TIMEOUT_ENV_OVERRIDE};

pub use anthropic::AnthropicProvider;
pub use gemini::GeminiProvider;
pub use openai::OpenAiBearerAuth;
pub use openai::OpenAiCompactionPolicy;
#[cfg(any(test, feature = "runtime-tests"))]
pub use openai::OpenAiResponsesTransportContract;
#[cfg(any(test, feature = "runtime-tests"))]
pub use openai::{
    accumulate_chat_completion_stream_events, build_chat_completion_messages,
    build_chat_completion_request, build_openai_input, classify_openai_chat_completion_error,
    parse_chat_completion_response, parse_openai_response, send_chat_completion_stream_request,
};
pub use openai::{
    build_openai_responses_request, OpenAiChatCompletionsProvider, OpenAiCodexProvider,
    OpenAiProvider,
};

/// Route-scoped HTTP client and timeout policy.
///
/// Each inference route owns its own `reqwest::Client` so connection pooling
/// never mixes client-level `connect` or `total` budgets across providers or
/// endpoints. A request resolves one effective `HttpTimeouts` snapshot and
/// shares it across connect, send/headers, body, idle, total, and trace
/// diagnostics.
#[derive(Clone)]
pub(super) struct ProviderHttpClient {
    route_timeouts: ProviderTimeoutsConfig,
    client: Client,
    client_budgets: (Duration, Option<Duration>),
}

impl ProviderHttpClient {
    pub(super) fn from_runtime_config(provider_config: &ProviderRuntimeConfig) -> Result<Self> {
        let route_timeouts = effective_route_timeouts(provider_config);
        let initial = resolve_http_timeouts(&route_timeouts);
        let client = build_provider_http_client(Some(initial.connect), initial.total)?;
        Ok(Self {
            route_timeouts,
            client,
            client_budgets: (initial.connect, initial.total),
        })
    }

    pub(super) fn for_request(&self) -> Result<(Client, HttpTimeouts)> {
        let timeouts = resolve_http_timeouts(&self.route_timeouts);
        let budgets = (timeouts.connect, timeouts.total);
        let client = if budgets == self.client_budgets {
            self.client.clone()
        } else {
            build_provider_http_client(Some(timeouts.connect), timeouts.total)?
        };
        Ok((client, timeouts))
    }

    pub(super) fn initial_client(&self) -> Client {
        self.client.clone()
    }
}

#[cfg(any(test, feature = "runtime-tests"))]
pub(super) fn build_http_client() -> Result<Client> {
    let timeouts = http_timeouts();
    build_provider_http_client(Some(timeouts.connect), timeouts.total)
}

pub(crate) fn build_oauth_http_client() -> Result<Client> {
    // Refresh previously shared only the optional legacy total cap without
    // inheriting inference connect or per-provider timeout budgets.
    build_provider_http_client(None, oauth_legacy_total_timeout())
}

fn build_provider_http_client(
    connect: Option<Duration>,
    total: Option<Duration>,
) -> Result<Client> {
    // Every model dispatch must pass through the explicit admission hook.
    let mut builder = Client::builder()
        .retry(reqwest::retry::never())
        .redirect(reqwest::redirect::Policy::none());
    if let Some(connect) = connect {
        builder = builder.connect_timeout(connect);
    }
    if let Some(timeout) = total {
        builder = builder.timeout(timeout);
    }
    builder.build().context("failed to build HTTP client")
}

#[cfg(test)]
mod constructor_fixtures;

#[cfg(test)]
pub(super) fn test_http_timeouts() -> HttpTimeouts {
    http_timeouts()
}
