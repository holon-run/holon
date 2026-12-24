use std::collections::HashSet;
use std::net::IpAddr;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use reqwest::redirect::Policy;
use reqwest::{Client, StatusCode, Url};
use serde_json::{json, Map, Value};

use crate::budget::estimate_context_budget;
use crate::openai_chat::has_trailing_version_segment;
use crate::provider::{
    ProviderDispatchGuard, ProviderInputTokenCount, ProviderInputTokenCountOutcome,
    ProviderInputTokenCountSource,
};

const CAPABILITY_UNKNOWN: u8 = 0;
const CAPABILITY_SUPPORTED: u8 = 1;
const CAPABILITY_UNSUPPORTED: u8 = 2;

const DEFAULT_TOKEN_COUNT_TIMEOUT: Duration = Duration::from_secs(3);
const CONNECT_TIMEOUT_CAP: Duration = Duration::from_secs(2);

fn process_unsupported_tokenize_routes() -> &'static Mutex<HashSet<(String, String)>> {
    static UNSUPPORTED: OnceLock<Mutex<HashSet<(String, String)>>> = OnceLock::new();
    UNSUPPORTED.get_or_init(|| Mutex::new(HashSet::new()))
}

fn is_route_marked_unsupported(route_provider: &str, root_url: &str) -> bool {
    let cache = process_unsupported_tokenize_routes()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    cache.contains(&(route_provider.to_string(), root_url.to_string()))
}

fn mark_route_unsupported(route_provider: &str, root_url: &str) {
    let mut cache = process_unsupported_tokenize_routes()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    cache.insert((route_provider.to_string(), root_url.to_string()));
}

/// Bounded llama.cpp `/apply-template` + `/tokenize` pre-send token counter.
///
/// Strictly targets the same configured endpoint without following redirects,
/// caches permanent unsupported status codes (404/405/501), and returns
/// content-free fallback reasons on timeout or error.
#[derive(Clone)]
pub(in crate::provider::transports::openai) struct LlamaCppTokenCounter {
    client: Option<Client>,
    capability: Arc<AtomicU8>,
    timeout: Duration,
}

impl LlamaCppTokenCounter {
    pub(in crate::provider::transports::openai) fn new() -> Self {
        Self::with_timeout(DEFAULT_TOKEN_COUNT_TIMEOUT)
    }

    pub(in crate::provider::transports::openai) fn with_timeout(timeout: Duration) -> Self {
        let client = Client::builder()
            .redirect(Policy::none())
            .connect_timeout(timeout.min(CONNECT_TIMEOUT_CAP))
            .build()
            .ok();
        Self {
            client,
            capability: Arc::new(AtomicU8::new(CAPABILITY_UNKNOWN)),
            timeout,
        }
    }

    pub(in crate::provider::transports::openai) async fn count_chat_request_tokens(
        &self,
        route_provider: &str,
        base_url: &str,
        body: &Value,
        output_fields: &[&str],
        headers: &[(&str, String)],
        dispatch_guard: Option<&dyn ProviderDispatchGuard>,
    ) -> ProviderInputTokenCountOutcome {
        if !is_llamacpp_token_count_eligible(route_provider, base_url) {
            return ProviderInputTokenCountOutcome::fallback("provider_count_not_enabled");
        }
        if self.capability.load(Ordering::Relaxed) == CAPABILITY_UNSUPPORTED {
            return ProviderInputTokenCountOutcome::fallback("endpoint_unsupported");
        }
        if let Some(guard) = dispatch_guard {
            match guard.before_auxiliary_dispatch() {
                Ok(true) => {}
                Ok(false) | Err(_) => {
                    return ProviderInputTokenCountOutcome::fallback("auxiliary_dispatch_skipped");
                }
            }
        }
        let Some(client) = self.client.as_ref() else {
            return ProviderInputTokenCountOutcome::fallback("http_client_unavailable");
        };
        let Some(root_url) = llamacpp_root_url(base_url) else {
            return ProviderInputTokenCountOutcome::fallback("invalid_base_url");
        };
        if is_route_marked_unsupported(route_provider, &root_url) {
            self.capability
                .store(CAPABILITY_UNSUPPORTED, Ordering::Relaxed);
            return ProviderInputTokenCountOutcome::fallback("endpoint_unsupported");
        }
        let Some(messages) = body.get("messages").filter(|value| value.is_array()) else {
            return ProviderInputTokenCountOutcome::fallback("missing_messages");
        };

        let mut template_payload = Map::new();
        template_payload.insert("messages".to_string(), messages.clone());
        if let Some(tools) = body
            .get("tools")
            .filter(|value| value.as_array().is_some_and(|items| !items.is_empty()))
        {
            template_payload.insert("tools".to_string(), tools.clone());
        }
        template_payload.insert("add_generation_prompt".to_string(), Value::Bool(true));

        let deadline = Instant::now() + self.timeout;
        let apply_template_url = format!("{root_url}/apply-template");
        let template_json = match self
            .post_json(
                client,
                route_provider,
                &root_url,
                &apply_template_url,
                &Value::Object(template_payload),
                headers,
                deadline,
                "apply_template",
            )
            .await
        {
            Ok(json) => json,
            Err(reason) => return ProviderInputTokenCountOutcome::fallback(reason),
        };
        let Some(rendered_prompt) = template_json.get("prompt").and_then(Value::as_str) else {
            return ProviderInputTokenCountOutcome::fallback("apply_template_invalid_response");
        };

        let tokenize_url = format!("{root_url}/tokenize");
        let tokenize_payload = json!({
            "content": rendered_prompt,
            "add_special": true,
            "parse_special": true,
        });
        let tokenize_json = match self
            .post_json(
                client,
                route_provider,
                &root_url,
                &tokenize_url,
                &tokenize_payload,
                headers,
                deadline,
                "tokenize",
            )
            .await
        {
            Ok(json) => json,
            Err(reason) => return ProviderInputTokenCountOutcome::fallback(reason),
        };
        let Some(text_tokens) = tokenize_json
            .get("tokens")
            .and_then(Value::as_array)
            .map(Vec::len)
        else {
            return ProviderInputTokenCountOutcome::fallback("tokenize_invalid_response");
        };

        // `/apply-template` + `/tokenize` counts text tokens; preserve image
        // admission reserves when the request carries inline/remote images.
        let image_reserve_tokens =
            estimate_context_budget(Some(usize::MAX), 0, body, output_fields)
                .map_or(0, |budget| budget.image_reserve_tokens);

        self.capability
            .store(CAPABILITY_SUPPORTED, Ordering::Relaxed);
        ProviderInputTokenCountOutcome::counted(ProviderInputTokenCount {
            input_tokens: text_tokens.saturating_add(image_reserve_tokens),
            source: ProviderInputTokenCountSource::LlamaCppTokenize,
            template_applied: true,
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn post_json(
        &self,
        client: &Client,
        route_provider: &str,
        root_url: &str,
        url: &str,
        payload: &Value,
        headers: &[(&str, String)],
        deadline: Instant,
        stage: &'static str,
    ) -> Result<Value, String> {
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            return Err("timeout".to_string());
        };
        let Ok(body_bytes) = serde_json::to_vec(payload) else {
            return Err(format!("{stage}_encode_failed"));
        };
        let mut request = client
            .post(url)
            .header("content-type", "application/json")
            .body(body_bytes);
        for (name, value) in headers {
            if !name.eq_ignore_ascii_case("content-type") {
                request = request.header(*name, value);
            }
        }
        let response = match tokio::time::timeout(remaining, request.send()).await {
            Ok(Ok(response)) => response,
            Ok(Err(error)) if error.is_timeout() => return Err("timeout".to_string()),
            Ok(Err(_)) => return Err(format!("{stage}_transport_error")),
            Err(_) => return Err("timeout".to_string()),
        };

        let status = response.status();
        if status.is_redirection() {
            return Err("redirect_rejected".to_string());
        }
        if matches!(
            status,
            StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED | StatusCode::NOT_IMPLEMENTED
        ) {
            self.capability
                .store(CAPABILITY_UNSUPPORTED, Ordering::Relaxed);
            mark_route_unsupported(route_provider, root_url);
            return Err("endpoint_unsupported".to_string());
        }
        if !status.is_success() {
            return Err(format!("{stage}_http_{}", status.as_u16()));
        }

        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            return Err("timeout".to_string());
        };
        let bytes = match tokio::time::timeout(remaining, response.bytes()).await {
            Ok(Ok(bytes)) => bytes,
            Ok(Err(error)) if error.is_timeout() => return Err("timeout".to_string()),
            Ok(Err(_)) => return Err(format!("{stage}_body_error")),
            Err(_) => return Err("timeout".to_string()),
        };
        serde_json::from_slice(&bytes).map_err(|_| format!("{stage}_invalid_json"))
    }
}

/// Only allow llama.cpp token counting against the built-in `llamacpp`
/// provider or a custom (non-built-in) loopback endpoint. Built-in cloud
/// providers never receive `/apply-template` or `/tokenize` probes.
pub(crate) fn is_llamacpp_token_count_eligible(route_provider: &str, base_url: &str) -> bool {
    if route_provider == "llamacpp" {
        return true;
    }
    holon_domain::model_values::provider_definition(route_provider).is_none()
        && url_is_loopback(base_url)
}

fn url_is_loopback(base_url: &str) -> bool {
    let Ok(url) = Url::parse(base_url) else {
        return false;
    };
    let Some(host) = url.host_str() else {
        return false;
    };
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    let trimmed = host.trim_start_matches('[').trim_end_matches(']');
    trimmed.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

/// Derive the llama.cpp server root URL from an OpenAI-compatible `base_url`.
/// Preserves the exact scheme, host, port, and any non-version path prefix;
/// rejects queries and fragments.
pub(crate) fn llamacpp_root_url(base_url: &str) -> Option<String> {
    let mut url = Url::parse(base_url).ok()?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host().is_none()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return None;
    }
    let mut path = url.path().trim_end_matches('/').to_string();
    if let Some(stripped) = path.strip_suffix("/chat/completions") {
        path = stripped.trim_end_matches('/').to_string();
    }
    if has_trailing_version_segment(&path) {
        if let Some((prefix, _)) = path.rsplit_once('/') {
            path = prefix.trim_end_matches('/').to_string();
        } else {
            path.clear();
        }
    }
    url.set_path(&path);
    Some(url.as_str().trim_end_matches('/').to_string())
}

#[cfg(test)]
mod tests;
