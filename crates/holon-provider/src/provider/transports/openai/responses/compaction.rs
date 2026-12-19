use std::sync::OnceLock;
use std::time::{Duration, Instant};

use super::super::continuation::*;
use super::super::*;
use super::continuation::*;
use crate::provider::classify_provider_error;
use crate::provider::transports::http::DispatchGuardRejected;
use crate::provider::RemoteCompactionWindowState;

const UNSUPPORTED_COMPACT_ROUTE_TTL: Duration = Duration::from_secs(30 * 60);

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct OpenAiCompactRouteKey {
    provider: String,
    compact_url: String,
    model: String,
    account_scope: String,
}

#[derive(Debug, Clone, Copy)]
struct UnsupportedCompactRouteEntry {
    http_status: u16,
    recorded_at: Instant,
}

fn process_unsupported_compact_routes(
) -> &'static Mutex<HashMap<OpenAiCompactRouteKey, UnsupportedCompactRouteEntry>> {
    static CACHE: OnceLock<Mutex<HashMap<OpenAiCompactRouteKey, UnsupportedCompactRouteEntry>>> =
        OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn lock_unsupported_compact_routes(
) -> MutexGuard<'static, HashMap<OpenAiCompactRouteKey, UnsupportedCompactRouteEntry>> {
    match process_unsupported_compact_routes().lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

pub(in super::super) fn is_compact_route_unsupported(
    continuation: &Arc<Mutex<OpenAiContinuationState>>,
    provider: &str,
    compact_url: &str,
    model: &str,
    account_scope: &str,
) -> bool {
    compact_endpoint_unsupported_status(continuation, provider, compact_url, model, account_scope)
        .is_some()
}

pub(in super::super) fn openai_window_remote_compaction_state(
    continuation: &Arc<Mutex<OpenAiContinuationState>>,
    scope: &ContinuationScopeId,
    provider: &str,
    compact_url: &str,
    model: &str,
    account_scope: &str,
    compaction_policy: OpenAiCompactionPolicy,
) -> Option<RemoteCompactionWindowState> {
    if compaction_policy.trigger_input_tokens == 0 {
        return None;
    }
    if is_compact_route_unsupported(continuation, provider, compact_url, model, account_scope) {
        return None;
    }
    let window = {
        let state = lock_openai_continuation(continuation);
        state.windows.get(scope).cloned()
    }?;
    let effective_input_tokens = if window.latest_input_tokens > 0 {
        Some(window.latest_input_tokens)
    } else {
        Some(estimate_openai_provider_payload_tokens(
            &window.request_shape,
            openai_items_after_latest_compaction(&window.items),
        ))
    };
    Some(RemoteCompactionWindowState {
        active: true,
        effective_input_tokens,
        compacted: window.latest_compaction_index.is_some(),
    })
}

#[derive(Debug, thiserror::Error)]
#[error("optional compaction skipped by final admission")]
struct AuxiliaryDispatchSkipped;

#[derive(Debug)]
struct AuxiliaryDispatchGuard<'a>(&'a dyn ProviderDispatchGuard);

impl ProviderDispatchGuard for AuxiliaryDispatchGuard<'_> {
    fn before_dispatch(&self) -> Result<()> {
        if self.0.before_auxiliary_dispatch()? {
            Ok(())
        } else {
            Err(AuxiliaryDispatchSkipped.into())
        }
    }
}

#[derive(Debug)]
pub struct OpenAiCompactionCandidate<'a> {
    pub items: &'a [Value],
    pub retained_tail: &'a [Value],
    pub latest_compaction_index: Option<usize>,
}

pub async fn maybe_compact_openai_provider_window(
    continuation: &Arc<Mutex<OpenAiContinuationState>>,
    scope: Option<&ContinuationScopeId>,
    request_shape: &OpenAiRequestShape,
    compaction_policy: OpenAiCompactionPolicy,
    client: &Client,
    compact_url: String,
    headers: Vec<(&str, String)>,
    trace: Option<&ProviderHttpTrace>,
    agent_id: Option<&str>,
    provider: &str,
    model_ref: &str,
    model: &str,
    account_scope: &str,
    dispatch_guard: Option<&dyn ProviderDispatchGuard>,
) -> Result<Option<ProviderOpenAiRemoteCompactionDiagnostics>> {
    let Some(scope) = scope else {
        return Ok(None);
    };
    if let Some(guard) = dispatch_guard {
        if !guard.allows_auxiliary_dispatch()? {
            return Ok(None);
        }
    }
    let Some(window) = ({
        let state = lock_openai_continuation(continuation);
        state.windows.get(scope).cloned()
    }) else {
        return Ok(None);
    };
    let Some(trigger) =
        openai_compaction_trigger_for_window(&window, request_shape, compaction_policy)
    else {
        return Ok(None);
    };
    let candidate = match openai_provider_window_compaction_candidate(&window) {
        Ok(candidate) => candidate,
        Err(skip_reason) => {
            return Ok(Some(ProviderOpenAiRemoteCompactionDiagnostics {
                status: format!("skipped_{skip_reason}"),
                trigger_reason: Some(trigger.reason.into()),
                endpoint_kind: Some(OPENAI_RESPONSES_COMPACT_ENDPOINT_KIND.into()),
                http_status: None,
                input_items: Some(window.items.len()),
                output_items: None,
                compaction_items: None,
                latest_compaction_index: window.latest_compaction_index,
                estimated_input_tokens: trigger.estimated_input_tokens,
                trigger_input_tokens: Some(trigger.trigger_input_tokens),
                remote_window_effective_tokens: None,
                encrypted_content_hashes: None,
                encrypted_content_bytes: None,
                request_shape_hash: Some(request_shape_hash(request_shape)),
                continuation_generation: Some(window.generation),
                error: None,
            }));
        }
    };

    let input_items = candidate.items.len();
    let request_shape_hash = request_shape_hash(request_shape);
    if let Some(http_status) = compact_endpoint_unsupported_status(
        continuation,
        provider,
        &compact_url,
        model,
        account_scope,
    ) {
        return Ok(Some(openai_compact_unsupported_diagnostics(
            "skipped_unsupported_endpoint",
            trigger.reason,
            input_items,
            candidate.latest_compaction_index,
            trigger.estimated_input_tokens,
            Some(trigger.trigger_input_tokens),
            Some(request_shape_hash),
            Some(window.generation),
            http_status,
            None,
        )));
    }
    let compact_body = build_openai_compact_request_body(request_shape, candidate.items);
    let compacted = match send_openai_compact_request(
        client,
        compact_url.clone(),
        compact_body,
        headers,
        trace,
        agent_id,
        provider,
        model_ref,
        dispatch_guard,
    )
    .await
    {
        Ok(compacted) => compacted,
        Err(error) if error.is::<AuxiliaryDispatchSkipped>() => return Ok(None),
        Err(error) if error.is::<DispatchGuardRejected>() => return Err(error),
        Err(error) => {
            if is_non_persisted_compact_item_id_error(&error) {
                return Ok(Some(ProviderOpenAiRemoteCompactionDiagnostics {
                    status: "invalid_non_persisted_item_id".into(),
                    trigger_reason: Some(trigger.reason.into()),
                    endpoint_kind: Some(OPENAI_RESPONSES_COMPACT_ENDPOINT_KIND.into()),
                    http_status: error_status(&error),
                    input_items: Some(input_items),
                    output_items: None,
                    compaction_items: None,
                    latest_compaction_index: candidate.latest_compaction_index,
                    estimated_input_tokens: trigger.estimated_input_tokens,
                    trigger_input_tokens: Some(trigger.trigger_input_tokens),
                    remote_window_effective_tokens: None,
                    encrypted_content_hashes: None,
                    encrypted_content_bytes: None,
                    request_shape_hash: Some(request_shape_hash),
                    continuation_generation: Some(window.generation),
                    error: Some(error.to_string()),
                }));
            }
            if let Some(http_status) = unsupported_compact_endpoint_status(&error) {
                mark_compact_endpoint_unsupported(
                    continuation,
                    provider,
                    &compact_url,
                    model,
                    account_scope,
                    http_status,
                );
                return Ok(Some(openai_compact_unsupported_diagnostics(
                    "unsupported_endpoint",
                    trigger.reason,
                    input_items,
                    candidate.latest_compaction_index,
                    trigger.estimated_input_tokens,
                    Some(trigger.trigger_input_tokens),
                    Some(request_shape_hash),
                    Some(window.generation),
                    http_status,
                    Some(error.to_string()),
                )));
            }
            return Ok(Some(ProviderOpenAiRemoteCompactionDiagnostics {
                status: "failed".into(),
                trigger_reason: Some(trigger.reason.into()),
                endpoint_kind: Some(OPENAI_RESPONSES_COMPACT_ENDPOINT_KIND.into()),
                http_status: error_status(&error),
                input_items: Some(input_items),
                output_items: None,
                compaction_items: None,
                latest_compaction_index: candidate.latest_compaction_index,
                estimated_input_tokens: trigger.estimated_input_tokens,
                trigger_input_tokens: Some(trigger.trigger_input_tokens),
                remote_window_effective_tokens: None,
                encrypted_content_hashes: None,
                encrypted_content_bytes: None,
                request_shape_hash: Some(request_shape_hash),
                continuation_generation: Some(window.generation),
                error: Some(error.to_string()),
            }));
        }
    };
    if compacted.is_empty() {
        return Ok(Some(ProviderOpenAiRemoteCompactionDiagnostics {
            status: "rejected_empty_output".into(),
            trigger_reason: Some(trigger.reason.into()),
            endpoint_kind: Some(OPENAI_RESPONSES_COMPACT_ENDPOINT_KIND.into()),
            http_status: None,
            input_items: Some(input_items),
            output_items: Some(0),
            compaction_items: Some(0),
            latest_compaction_index: candidate.latest_compaction_index,
            estimated_input_tokens: trigger.estimated_input_tokens,
            trigger_input_tokens: Some(trigger.trigger_input_tokens),
            remote_window_effective_tokens: None,
            encrypted_content_hashes: Some(Vec::new()),
            encrypted_content_bytes: Some(Vec::new()),
            request_shape_hash: Some(request_shape_hash),
            continuation_generation: Some(window.generation),
            error: Some("OpenAI compact response returned an empty output window".into()),
        }));
    }

    let latest_compaction_index = latest_openai_compaction_index(&compacted);
    let encrypted_content_hashes = openai_compaction_encrypted_content_hashes(&compacted);
    let encrypted_content_bytes = openai_compaction_encrypted_content_bytes(&compacted);
    let compaction_items = encrypted_content_hashes.len();
    if compaction_items == 0 {
        return Ok(Some(ProviderOpenAiRemoteCompactionDiagnostics {
            status: "rejected_missing_compaction_item".into(),
            trigger_reason: Some(trigger.reason.into()),
            endpoint_kind: Some(OPENAI_RESPONSES_COMPACT_ENDPOINT_KIND.into()),
            http_status: None,
            input_items: Some(input_items),
            output_items: Some(compacted.len()),
            compaction_items: Some(0),
            latest_compaction_index: None,
            estimated_input_tokens: trigger.estimated_input_tokens,
            trigger_input_tokens: Some(trigger.trigger_input_tokens),
            remote_window_effective_tokens: None,
            encrypted_content_hashes: Some(Vec::new()),
            encrypted_content_bytes: Some(Vec::new()),
            request_shape_hash: Some(request_shape_hash),
            continuation_generation: Some(window.generation),
            error: Some("OpenAI compact response did not include a compaction item".into()),
        }));
    }

    let output_items = compacted.len();
    let (generation, remote_window_effective_tokens) = {
        let mut state = lock_openai_continuation(continuation);
        let current_generation = state.windows.get(scope).map(|current| current.generation);
        if current_generation != Some(window.generation) {
            return Ok(Some(ProviderOpenAiRemoteCompactionDiagnostics {
                status: "stale_generation".into(),
                trigger_reason: Some(trigger.reason.into()),
                endpoint_kind: Some(OPENAI_RESPONSES_COMPACT_ENDPOINT_KIND.into()),
                http_status: None,
                input_items: Some(input_items),
                output_items: Some(output_items),
                compaction_items: Some(compaction_items),
                latest_compaction_index,
                estimated_input_tokens: trigger.estimated_input_tokens,
                trigger_input_tokens: Some(trigger.trigger_input_tokens),
                remote_window_effective_tokens: None,
                encrypted_content_hashes: Some(encrypted_content_hashes),
                encrypted_content_bytes: Some(encrypted_content_bytes),
                request_shape_hash: Some(request_shape_hash),
                continuation_generation: current_generation,
                error: Some(format!(
                    "OpenAI provider window advanced while compact request was in flight; captured generation {}",
                    window.generation
                )),
            }));
        }
        let mut items = openai_compacted_replay_items(&compacted).to_vec();
        items.extend_from_slice(candidate.retained_tail);
        let latest_compaction_index = latest_openai_compaction_index(&items);
        let effective_tokens = estimate_openai_provider_payload_tokens(
            request_shape,
            openai_items_after_latest_compaction(&items),
        );
        let request_shape = request_shape.clone();
        let append_match_items = window.append_match_items.clone();
        state.next_generation = state.next_generation.saturating_add(1);
        let generation = state.next_generation;
        state.windows.insert(
            scope.clone(),
            Arc::new(OpenAiProviderWindow {
                response_id: None,
                request_shape,
                items,
                append_match_items,
                replay_loss_reason: None,
                latest_compaction_index,
                latest_input_tokens: 0,
                generation,
            }),
        );
        (generation, Some(effective_tokens))
    };

    Ok(Some(ProviderOpenAiRemoteCompactionDiagnostics {
        status: "compacted".into(),
        trigger_reason: Some(trigger.reason.into()),
        endpoint_kind: Some(OPENAI_RESPONSES_COMPACT_ENDPOINT_KIND.into()),
        http_status: None,
        input_items: Some(input_items),
        output_items: Some(output_items),
        compaction_items: Some(compaction_items),
        latest_compaction_index,
        estimated_input_tokens: trigger.estimated_input_tokens,
        trigger_input_tokens: Some(trigger.trigger_input_tokens),
        remote_window_effective_tokens,
        encrypted_content_hashes: Some(encrypted_content_hashes),
        encrypted_content_bytes: Some(encrypted_content_bytes),
        request_shape_hash: Some(request_shape_hash),
        continuation_generation: Some(generation),
        error: None,
    }))
}

pub async fn maybe_compact_openai_request_plan(
    continuation: &Arc<Mutex<OpenAiContinuationState>>,
    plan: &mut OpenAiRequestPlan,
    compaction_policy: OpenAiCompactionPolicy,
    client: &Client,
    compact_url: String,
    headers: Vec<(&str, String)>,
    trace: Option<&ProviderHttpTrace>,
    agent_id: Option<&str>,
    provider: &str,
    model_ref: &str,
    model: &str,
    account_scope: &str,
    dispatch_guard: Option<&dyn ProviderDispatchGuard>,
) -> Result<Option<ProviderOpenAiRemoteCompactionDiagnostics>> {
    if plan.diagnostics.request_lowering_mode != "incremental_continuation" {
        return Ok(None);
    }
    if let Some(guard) = dispatch_guard {
        if !guard.allows_auxiliary_dispatch()? {
            return Ok(None);
        }
    }
    let Some(scope) = plan.scope.as_ref() else {
        return Ok(None);
    };
    let Some(previous) = ({
        let state = lock_openai_continuation(continuation);
        state.windows.get(scope).cloned()
    }) else {
        return Ok(None);
    };
    if previous.response_id.is_none() {
        return Ok(None);
    }
    let Some(trigger) =
        openai_compaction_trigger_for_request_plan(&previous, plan, compaction_policy)
    else {
        return Ok(None);
    };
    let mut compactable_items = previous.items.clone();
    compactable_items.extend(plan.provider_input.clone());
    let candidate = match openai_compaction_candidate(&compactable_items) {
        Ok(candidate) => candidate,
        Err(skip_reason) => {
            return Ok(Some(ProviderOpenAiRemoteCompactionDiagnostics {
                status: format!("skipped_{skip_reason}"),
                trigger_reason: Some(trigger.reason.into()),
                endpoint_kind: Some(OPENAI_RESPONSES_COMPACT_ENDPOINT_KIND.into()),
                http_status: None,
                input_items: Some(compactable_items.len()),
                output_items: None,
                compaction_items: None,
                latest_compaction_index: latest_openai_compaction_index(&compactable_items),
                estimated_input_tokens: trigger.estimated_input_tokens,
                trigger_input_tokens: Some(trigger.trigger_input_tokens),
                remote_window_effective_tokens: None,
                encrypted_content_hashes: None,
                encrypted_content_bytes: None,
                request_shape_hash: Some(request_shape_hash(&plan.request_shape)),
                continuation_generation: Some(previous.generation),
                error: None,
            }));
        }
    };

    let input_items = candidate.items.len();
    let request_shape_hash = request_shape_hash(&plan.request_shape);
    if let Some(http_status) = compact_endpoint_unsupported_status(
        continuation,
        provider,
        &compact_url,
        model,
        account_scope,
    ) {
        return Ok(Some(openai_compact_unsupported_diagnostics(
            "skipped_unsupported_endpoint",
            trigger.reason,
            input_items,
            candidate.latest_compaction_index,
            trigger.estimated_input_tokens,
            Some(trigger.trigger_input_tokens),
            Some(request_shape_hash),
            Some(previous.generation),
            http_status,
            None,
        )));
    }
    let compact_body = build_openai_compact_request_body(&plan.request_shape, candidate.items);
    let compacted = match send_openai_compact_request(
        client,
        compact_url.clone(),
        compact_body,
        headers,
        trace,
        agent_id,
        provider,
        model_ref,
        dispatch_guard,
    )
    .await
    {
        Ok(compacted) => compacted,
        Err(error) if error.is::<AuxiliaryDispatchSkipped>() => return Ok(None),
        Err(error) if error.is::<DispatchGuardRejected>() => return Err(error),
        Err(error) => {
            if is_non_persisted_compact_item_id_error(&error) {
                return Ok(Some(ProviderOpenAiRemoteCompactionDiagnostics {
                    status: "invalid_non_persisted_item_id".into(),
                    trigger_reason: Some(trigger.reason.into()),
                    endpoint_kind: Some(OPENAI_RESPONSES_COMPACT_ENDPOINT_KIND.into()),
                    http_status: error_status(&error),
                    input_items: Some(input_items),
                    output_items: None,
                    compaction_items: None,
                    latest_compaction_index: candidate.latest_compaction_index,
                    estimated_input_tokens: trigger.estimated_input_tokens,
                    trigger_input_tokens: Some(trigger.trigger_input_tokens),
                    remote_window_effective_tokens: None,
                    encrypted_content_hashes: None,
                    encrypted_content_bytes: None,
                    request_shape_hash: Some(request_shape_hash),
                    continuation_generation: Some(previous.generation),
                    error: Some(error.to_string()),
                }));
            }
            if let Some(http_status) = unsupported_compact_endpoint_status(&error) {
                mark_compact_endpoint_unsupported(
                    continuation,
                    provider,
                    &compact_url,
                    model,
                    account_scope,
                    http_status,
                );
                return Ok(Some(openai_compact_unsupported_diagnostics(
                    "unsupported_endpoint",
                    trigger.reason,
                    input_items,
                    candidate.latest_compaction_index,
                    trigger.estimated_input_tokens,
                    Some(trigger.trigger_input_tokens),
                    Some(request_shape_hash),
                    Some(previous.generation),
                    http_status,
                    Some(error.to_string()),
                )));
            }
            if dispatch_guard.is_some()
                && matches!(
                    classify_provider_error(&error).kind,
                    ProviderFailureKind::Timeout
                        | ProviderFailureKind::Connection
                        | ProviderFailureKind::ServerError
                        | ProviderFailureKind::RateLimited
                )
            {
                return Err(error);
            }
            return Ok(Some(ProviderOpenAiRemoteCompactionDiagnostics {
                status: "failed".into(),
                trigger_reason: Some(trigger.reason.into()),
                endpoint_kind: Some(OPENAI_RESPONSES_COMPACT_ENDPOINT_KIND.into()),
                http_status: error_status(&error),
                input_items: Some(input_items),
                output_items: None,
                compaction_items: None,
                latest_compaction_index: candidate.latest_compaction_index,
                estimated_input_tokens: trigger.estimated_input_tokens,
                trigger_input_tokens: Some(trigger.trigger_input_tokens),
                remote_window_effective_tokens: None,
                encrypted_content_hashes: None,
                encrypted_content_bytes: None,
                request_shape_hash: Some(request_shape_hash),
                continuation_generation: Some(previous.generation),
                error: Some(error.to_string()),
            }));
        }
    };
    if compacted.is_empty() {
        return Ok(Some(ProviderOpenAiRemoteCompactionDiagnostics {
            status: "rejected_empty_output".into(),
            trigger_reason: Some(trigger.reason.into()),
            endpoint_kind: Some(OPENAI_RESPONSES_COMPACT_ENDPOINT_KIND.into()),
            http_status: None,
            input_items: Some(input_items),
            output_items: Some(0),
            compaction_items: Some(0),
            latest_compaction_index: candidate.latest_compaction_index,
            estimated_input_tokens: trigger.estimated_input_tokens,
            trigger_input_tokens: Some(trigger.trigger_input_tokens),
            remote_window_effective_tokens: None,
            encrypted_content_hashes: Some(Vec::new()),
            encrypted_content_bytes: Some(Vec::new()),
            request_shape_hash: Some(request_shape_hash),
            continuation_generation: Some(previous.generation),
            error: Some("OpenAI compact response returned an empty output window".into()),
        }));
    }

    let latest_compaction_index = latest_openai_compaction_index(&compacted);
    let encrypted_content_hashes = openai_compaction_encrypted_content_hashes(&compacted);
    let encrypted_content_bytes = openai_compaction_encrypted_content_bytes(&compacted);
    let compaction_items = encrypted_content_hashes.len();
    if compaction_items == 0 {
        return Ok(Some(ProviderOpenAiRemoteCompactionDiagnostics {
            status: "rejected_missing_compaction_item".into(),
            trigger_reason: Some(trigger.reason.into()),
            endpoint_kind: Some(OPENAI_RESPONSES_COMPACT_ENDPOINT_KIND.into()),
            http_status: None,
            input_items: Some(input_items),
            output_items: Some(compacted.len()),
            compaction_items: Some(0),
            latest_compaction_index: None,
            estimated_input_tokens: trigger.estimated_input_tokens,
            trigger_input_tokens: Some(trigger.trigger_input_tokens),
            remote_window_effective_tokens: None,
            encrypted_content_hashes: Some(Vec::new()),
            encrypted_content_bytes: Some(Vec::new()),
            request_shape_hash: Some(request_shape_hash),
            continuation_generation: Some(previous.generation),
            error: Some("OpenAI compact response did not include a compaction item".into()),
        }));
    }

    let current_generation = {
        let state = lock_openai_continuation(continuation);
        state.windows.get(&scope).map(|current| current.generation)
    };
    if current_generation != Some(previous.generation) {
        return Ok(Some(ProviderOpenAiRemoteCompactionDiagnostics {
            status: "stale_generation".into(),
            trigger_reason: Some(trigger.reason.into()),
            endpoint_kind: Some(OPENAI_RESPONSES_COMPACT_ENDPOINT_KIND.into()),
            http_status: None,
            input_items: Some(input_items),
            output_items: Some(compacted.len()),
            compaction_items: Some(compaction_items),
            latest_compaction_index,
            estimated_input_tokens: trigger.estimated_input_tokens,
            trigger_input_tokens: Some(trigger.trigger_input_tokens),
            remote_window_effective_tokens: None,
            encrypted_content_hashes: Some(encrypted_content_hashes),
            encrypted_content_bytes: Some(encrypted_content_bytes),
            request_shape_hash: Some(request_shape_hash),
            continuation_generation: current_generation,
            error: Some(format!(
                "OpenAI provider window advanced while compact request was in flight; captured generation {}",
                previous.generation
            )),
        }));
    }

    let output_items = compacted.len();
    let mut provider_input = openai_compacted_replay_items(&compacted).to_vec();
    provider_input.extend_from_slice(candidate.retained_tail);
    let remote_window_effective_tokens = Some(estimate_openai_provider_payload_tokens(
        &plan.request_shape,
        openai_items_after_latest_compaction(&provider_input),
    ));
    plan.body["input"] = Value::Array(provider_input.clone());
    if let Some(object) = plan.body.as_object_mut() {
        object.remove("previous_response_id");
    }
    plan.provider_input = provider_input;
    plan.diagnostics.request_lowering_mode = "provider_window_compacted".into();

    Ok(Some(ProviderOpenAiRemoteCompactionDiagnostics {
        status: "compacted".into(),
        trigger_reason: Some(trigger.reason.into()),
        endpoint_kind: Some(OPENAI_RESPONSES_COMPACT_ENDPOINT_KIND.into()),
        http_status: None,
        input_items: Some(input_items),
        output_items: Some(output_items),
        compaction_items: Some(compaction_items),
        latest_compaction_index,
        estimated_input_tokens: trigger.estimated_input_tokens,
        trigger_input_tokens: Some(trigger.trigger_input_tokens),
        remote_window_effective_tokens,
        encrypted_content_hashes: Some(encrypted_content_hashes),
        encrypted_content_bytes: Some(encrypted_content_bytes),
        request_shape_hash: Some(request_shape_hash),
        continuation_generation: Some(previous.generation),
        error: None,
    }))
}

fn compact_endpoint_unsupported_status(
    continuation: &Arc<Mutex<OpenAiContinuationState>>,
    provider: &str,
    compact_url: &str,
    model: &str,
    account_scope: &str,
) -> Option<u16> {
    if let Some(status) = lock_openai_continuation(continuation)
        .unsupported_compact_endpoints
        .get(compact_url)
        .copied()
    {
        return Some(status);
    }
    let key = OpenAiCompactRouteKey {
        provider: provider.to_string(),
        compact_url: compact_url.to_string(),
        model: model.to_string(),
        account_scope: account_scope.to_string(),
    };
    let mut cache = lock_unsupported_compact_routes();
    let entry = cache.get(&key).copied()?;
    if entry.recorded_at.elapsed() >= UNSUPPORTED_COMPACT_ROUTE_TTL {
        cache.remove(&key);
        return None;
    }
    Some(entry.http_status)
}

fn mark_compact_endpoint_unsupported(
    continuation: &Arc<Mutex<OpenAiContinuationState>>,
    provider: &str,
    compact_url: &str,
    model: &str,
    account_scope: &str,
    http_status: u16,
) {
    {
        let mut state = lock_openai_continuation(continuation);
        state
            .unsupported_compact_endpoints
            .insert(compact_url.to_string(), http_status);
    }
    let key = OpenAiCompactRouteKey {
        provider: provider.to_string(),
        compact_url: compact_url.to_string(),
        model: model.to_string(),
        account_scope: account_scope.to_string(),
    };
    lock_unsupported_compact_routes().insert(
        key,
        UnsupportedCompactRouteEntry {
            http_status,
            recorded_at: Instant::now(),
        },
    );
}

fn unsupported_compact_endpoint_status(error: &anyhow::Error) -> Option<u16> {
    if is_non_persisted_compact_item_id_error(error) {
        return None;
    }
    let status = error_status(error)?;
    match status {
        404 | 405 | 410 | 501 => Some(status),
        _ => None,
    }
}

fn is_non_persisted_compact_item_id_error(error: &anyhow::Error) -> bool {
    error_status(error) == Some(404)
        && crate::provider::provider_error_code(error) == Some("non_persisted_item_id")
}

pub(super) fn error_status(error: &anyhow::Error) -> Option<u16> {
    error
        .downcast_ref::<ProviderTransportError>()
        .and_then(|error| error.status)
}

fn openai_compact_unsupported_diagnostics(
    status: &str,
    trigger_reason: &str,
    input_items: usize,
    latest_compaction_index: Option<usize>,
    estimated_input_tokens: Option<u64>,
    trigger_input_tokens: Option<u64>,
    request_shape_hash: Option<String>,
    continuation_generation: Option<u64>,
    http_status: u16,
    error: Option<String>,
) -> ProviderOpenAiRemoteCompactionDiagnostics {
    ProviderOpenAiRemoteCompactionDiagnostics {
        status: status.into(),
        trigger_reason: Some(trigger_reason.into()),
        endpoint_kind: Some(OPENAI_RESPONSES_COMPACT_ENDPOINT_KIND.into()),
        http_status: Some(http_status),
        input_items: Some(input_items),
        output_items: None,
        compaction_items: None,
        latest_compaction_index,
        estimated_input_tokens,
        trigger_input_tokens,
        remote_window_effective_tokens: None,
        encrypted_content_hashes: None,
        encrypted_content_bytes: None,
        request_shape_hash,
        continuation_generation,
        error,
    }
}

#[derive(Clone, Copy, Debug)]
pub struct OpenAiCompactionTrigger {
    pub reason: &'static str,
    pub estimated_input_tokens: Option<u64>,
    pub trigger_input_tokens: u64,
}

pub(in super::super) fn openai_compaction_trigger_for_window(
    window: &OpenAiProviderWindow,
    request_shape: &OpenAiRequestShape,
    policy: OpenAiCompactionPolicy,
) -> Option<OpenAiCompactionTrigger> {
    if policy.trigger_input_tokens == 0 {
        return None;
    }
    if window.latest_input_tokens > 0 {
        return (window.latest_input_tokens >= policy.trigger_input_tokens).then_some(
            OpenAiCompactionTrigger {
                reason: "token_budget_pressure",
                estimated_input_tokens: None,
                trigger_input_tokens: policy.trigger_input_tokens,
            },
        );
    }

    let estimated = estimate_openai_provider_payload_tokens(
        request_shape,
        openai_items_after_latest_compaction(&window.items),
    );
    (estimated >= policy.trigger_input_tokens).then_some(OpenAiCompactionTrigger {
        reason: "estimated_window_pressure",
        estimated_input_tokens: Some(estimated),
        trigger_input_tokens: policy.trigger_input_tokens,
    })
}

pub fn openai_compaction_trigger_for_request_plan(
    previous: &OpenAiProviderWindow,
    plan: &OpenAiRequestPlan,
    policy: OpenAiCompactionPolicy,
) -> Option<OpenAiCompactionTrigger> {
    if policy.trigger_input_tokens == 0 {
        return None;
    }
    let latest = latest_openai_compaction_index(&plan.provider_input)
        .map(|index| previous.items.len() + index)
        .or_else(|| latest_openai_compaction_index(&previous.items));
    if previous.latest_input_tokens == 0 && latest.is_some() {
        return None;
    }
    let estimated = previous
        .items
        .iter()
        .chain(&plan.provider_input)
        .skip(latest.map_or(0, |index| index + 1))
        .map(estimate_compaction_json_tokens)
        .fold(
            estimate_compaction_json_tokens(&plan.request_shape.wire_shape),
            usize::saturating_add,
        )
        .saturating_add(1) as u64;
    (estimated >= policy.trigger_input_tokens).then_some(OpenAiCompactionTrigger {
        reason: "estimated_window_pressure",
        estimated_input_tokens: Some(estimated),
        trigger_input_tokens: policy.trigger_input_tokens,
    })
}

pub fn estimate_compaction_json_tokens(value: &Value) -> usize {
    struct Length(usize);
    impl std::io::Write for Length {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0 = self.0.saturating_add(bytes.len());
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut length = Length(0);
    match serde_json::to_writer(&mut length, value) {
        Ok(()) => length.0.saturating_add(3) / 4,
        Err(_) => 1,
    }
}

pub fn estimate_openai_provider_payload_tokens(
    request_shape: &OpenAiRequestShape,
    input_items: &[Value],
) -> u64 {
    let shape_tokens = estimate_compaction_json_tokens(&request_shape.wire_shape);
    let input_tokens = input_items
        .iter()
        .map(estimate_compaction_json_tokens)
        .fold(0usize, usize::saturating_add);
    shape_tokens.saturating_add(input_tokens).saturating_add(1) as u64
}

pub fn openai_items_after_latest_compaction(items: &[Value]) -> &[Value] {
    latest_openai_compaction_index(items)
        .map(|index| &items[index.saturating_add(1)..])
        .unwrap_or(items)
}

pub fn openai_provider_window_compaction_candidate(
    window: &OpenAiProviderWindow,
) -> std::result::Result<OpenAiCompactionCandidate<'_>, &'static str> {
    openai_compaction_candidate(&window.items)
}

fn openai_compaction_candidate(
    items: &[Value],
) -> std::result::Result<OpenAiCompactionCandidate<'_>, &'static str> {
    let boundary = latest_complete_openai_tool_call_boundary(items).ok_or("no_safe_boundary")?;
    debug_assert!(boundary > 0);

    let compact_items = &items[..boundary];
    if has_unpaired_openai_tool_call(&compact_items) {
        return Err("unpaired_tool_call");
    }

    Ok(OpenAiCompactionCandidate {
        latest_compaction_index: latest_openai_compaction_index(&compact_items),
        items: compact_items,
        retained_tail: &items[boundary..],
    })
}

fn openai_compacted_replay_items(compacted: &[Value]) -> &[Value] {
    latest_openai_compaction_index(compacted)
        .map(|index| &compacted[index..])
        .unwrap_or(compacted)
}

fn latest_complete_openai_tool_call_boundary(items: &[Value]) -> Option<usize> {
    let mut function_calls = HashSet::new();
    let mut custom_tool_calls = HashSet::new();
    let mut function_outputs = HashSet::new();
    let mut custom_tool_outputs = HashSet::new();
    let mut latest_complete_boundary = None;

    for (index, item) in items.iter().enumerate() {
        let Some(call_id) = item.get("call_id").and_then(Value::as_str) else {
            if openai_tool_call_sets_are_complete(
                &function_calls,
                &function_outputs,
                &custom_tool_calls,
                &custom_tool_outputs,
            ) {
                latest_complete_boundary = Some(index + 1);
            }
            continue;
        };
        match item.get("type").and_then(Value::as_str) {
            Some("function_call") => {
                function_calls.insert(call_id);
            }
            Some("custom_tool_call") => {
                custom_tool_calls.insert(call_id);
            }
            Some("function_call_output") => {
                function_outputs.insert(call_id);
            }
            Some("custom_tool_call_output") => {
                custom_tool_outputs.insert(call_id);
            }
            _ => {}
        }
        if openai_tool_call_sets_are_complete(
            &function_calls,
            &function_outputs,
            &custom_tool_calls,
            &custom_tool_outputs,
        ) {
            latest_complete_boundary = Some(index + 1);
        }
    }

    latest_complete_boundary
}

fn openai_tool_call_sets_are_complete(
    function_calls: &HashSet<&str>,
    function_outputs: &HashSet<&str>,
    custom_tool_calls: &HashSet<&str>,
    custom_tool_outputs: &HashSet<&str>,
) -> bool {
    function_calls.is_subset(function_outputs) && custom_tool_calls.is_subset(custom_tool_outputs)
}

fn has_unpaired_openai_tool_call(items: &[Value]) -> bool {
    let mut function_calls = HashSet::new();
    let mut custom_tool_calls = HashSet::new();
    let mut function_outputs = HashSet::new();
    let mut custom_tool_outputs = HashSet::new();

    for item in items {
        let Some(call_id) = item.get("call_id").and_then(Value::as_str) else {
            continue;
        };
        match item.get("type").and_then(Value::as_str) {
            Some("function_call") => {
                function_calls.insert(call_id);
            }
            Some("custom_tool_call") => {
                custom_tool_calls.insert(call_id);
            }
            Some("function_call_output") => {
                function_outputs.insert(call_id);
            }
            Some("custom_tool_call_output") => {
                custom_tool_outputs.insert(call_id);
            }
            _ => {}
        }
    }

    !openai_tool_call_sets_are_complete(
        &function_calls,
        &function_outputs,
        &custom_tool_calls,
        &custom_tool_outputs,
    )
}

fn build_openai_compact_request_body(request_shape: &OpenAiRequestShape, items: &[Value]) -> Value {
    let compact_items = sanitize_openai_store_false_compact_items(items);
    let mut body = json!({
        "model": request_shape.wire_shape.get("model").cloned().unwrap_or(Value::Null),
        "input": compact_items,
        "instructions": request_shape
            .wire_shape
            .get("instructions")
            .cloned()
            .unwrap_or_else(|| Value::String(request_shape.prompt_frame.system_prompt.clone())),
        "tools": request_shape
            .wire_shape
            .get("tools")
            .cloned()
            .unwrap_or_else(|| Value::Array(Vec::new())),
        "parallel_tool_calls": request_shape
            .wire_shape
            .get("parallel_tool_calls")
            .cloned()
            .unwrap_or(Value::Bool(false)),
    });
    if let Some(reasoning) = request_shape.wire_shape.get("reasoning") {
        if !reasoning.is_null() {
            body["reasoning"] = reasoning.clone();
        }
    }
    if let Some(text) = request_shape.wire_shape.get("text") {
        body["text"] = text.clone();
    }
    body
}

fn sanitize_openai_store_false_compact_items(items: &[Value]) -> Vec<Value> {
    items
        .iter()
        .map(canonicalize_openai_provider_item)
        .collect()
}

pub struct OpenAiCompactedItems {
    pub items: Vec<Value>,
}

impl std::ops::Deref for OpenAiCompactedItems {
    type Target = [Value];
    fn deref(&self) -> &Self::Target {
        &self.items
    }
}

pub async fn send_openai_compact_request(
    client: &Client,
    url: String,
    body: Value,
    headers: Vec<(&str, String)>,
    trace: Option<&ProviderHttpTrace>,
    agent_id: Option<&str>,
    provider: &str,
    model_ref: &str,
    dispatch_guard: Option<&dyn ProviderDispatchGuard>,
) -> Result<OpenAiCompactedItems> {
    let result = async {
        let request_trace = trace.and_then(|trace| {
            trace.begin_request(
                agent_id,
                provider,
                Some(model_ref),
                url.as_str(),
                OPENAI_RESPONSES_COMPACT_ENDPOINT_KIND,
                &headers,
                &body,
            )
        });
        let mut request = client.post(&url).header("content-type", "application/json");
        for (name, value) in headers {
            request = request.header(name, value);
        }
        // The compact probe is auxiliary: callers treat its contract
        // rejections (unsupported endpoint, non-persisted item ids) as
        // graceful skip signals, so they must not cool down or consume the
        // candidate ahead of the main inference dispatch.
        if let Some(guard) = dispatch_guard {
            guard.declare_adapter_correctable_dispatch();
        }

        let auxiliary_guard = dispatch_guard.map(AuxiliaryDispatchGuard);
        let response = send_openai_request(
            request.body(serde_json::to_vec(&body)?),
            "OpenAI compact request failed",
            "request_send",
            provider,
            Some(model_ref),
            Some(url.as_str()),
            RequestDeadline::FullRequest,
            request_trace.as_ref(),
            auxiliary_guard
                .as_ref()
                .map(|guard| guard as &dyn ProviderDispatchGuard),
        )
        .await?;
        trace_response_headers(
            request_trace.as_ref(),
            response.status(),
            response.headers(),
        );

        if !response.status().is_success() {
            let status = response.status();
            let retry_after = parse_retry_after(response.headers());
            let body = read_error_response_body(response, request_trace.as_ref()).await?;
            return Err(classify_status_error_with_trace(
                "OpenAI compact request failed",
                "response_status",
                Some(provider),
                Some(model_ref),
                Some(url.as_str()),
                status,
                body,
                request_trace.as_ref(),
                retry_after,
            ));
        }
        let response_body =
            match tokio::time::timeout(response_body_timeout(), response.text()).await {
                Ok(Ok(text)) => text,
                Ok(Err(error)) => {
                    return Err(classify_reqwest_transport_error_with_trace(
                        "OpenAI compact response body failed",
                        "response_body",
                        provider,
                        Some(model_ref),
                        Some(url.as_str()),
                        error,
                        request_trace.as_ref(),
                    ));
                }
                Err(_) => {
                    return Err(timeout_transport_error_with_trace(
                        "OpenAI compact response body read timed out",
                        "response_body",
                        provider,
                        Some(model_ref),
                        Some(url.as_str()),
                        format!("timed out after {:?}", response_body_timeout()),
                        request_trace.as_ref(),
                    ))
                }
            };
        trace_response_body(request_trace.as_ref(), &response_body);
        let parsed: Value = serde_json::from_str(&response_body)
            .map_err(|error| invalid_response_error("invalid OpenAI compact JSON", error))?;
        let output = parsed
            .get("output")
            .and_then(Value::as_array)
            .ok_or_else(|| {
                invalid_response_error(
                    "OpenAI compact response did not contain output array",
                    "missing output array",
                )
            })?;
        Ok(OpenAiCompactedItems {
            items: output
                .iter()
                .map(canonicalize_openai_provider_item)
                .collect(),
        })
    }
    .await;
    if let Some(guard) = dispatch_guard {
        guard.after_request(result.as_ref().map(|_| None))?;
    }
    result
}
