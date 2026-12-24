use super::*;
use crate::{
    config::{
        CredentialKind, CredentialSource, ModelRef, ProviderEndpointId, ProviderId,
        ProviderTransportKind,
    },
    host::RuntimeHost,
    model_catalog::{ModelCapabilityOverride, ModelRuntimeOverride},
    runtime::tests::support::StubProvider,
    tool::tools::view_image,
    types::{AuthorityClass, ViewImageResult},
};
use axum::{http::StatusCode, routing::post, Json, Router};
use serde_json::{json, Value};
use std::sync::atomic::Ordering;
use tempfile::{tempdir, TempDir};

struct VisionServer {
    url: String,
    calls: Arc<AtomicUsize>,
    models: Arc<StdMutex<Vec<String>>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for VisionServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl VisionServer {
    async fn new(label: &str, status: StatusCode) -> Self {
        Self::new_scripted(label, status, false).await
    }

    async fn new_scripted(label: &str, status: StatusCode, correction_failure: bool) -> Self {
        let calls = Arc::new(AtomicUsize::new(0));
        let models = Arc::new(StdMutex::new(Vec::new()));
        let observed_calls = calls.clone();
        let observed_models = models.clone();
        let label = label.to_string();
        let app = Router::new().route(
                "/v1/chat/completions",
                post(move |Json(request): Json<Value>| {
                    let calls = observed_calls.clone();
                    let models = observed_models.clone();
                    let label = label.clone();
                    async move {
                        let call = calls.fetch_add(1, Ordering::SeqCst);
                        models.lock().unwrap().push(request["model"].as_str().unwrap().to_string());
                        let invalid_first_response = correction_failure && call % 2 == 0;
                        let status = if invalid_first_response { StatusCode::OK } else { status };
                        let body = if status.is_success() {
                            json!({
                                "id": "vision-test", "object": "chat.completion",
                                "model": request["model"],
                                "choices": [{
                                    "index": 0, "finish_reason": "stop",
                                    "message": {"role": "assistant", "content": if invalid_first_response {
                                        "invalid observation".to_string()
                                    } else { json!({
                                        "type": "visual_observation", "schema": "visual_observation.v1",
                                        "summary": label, "uncertainties": [],
                                    }).to_string() }},
                                }],
                                "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2},
                            })
                        } else {
                            json!({"error": {"message": label, "type": "invalid_request_error", "code": "invalid_request_error"}})
                        };
                        (status, Json(body))
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self {
            url,
            calls,
            models,
            task,
        }
    }

    async fn new_gemini(label: &str) -> Self {
        let calls = Arc::new(AtomicUsize::new(0));
        let models = Arc::new(StdMutex::new(Vec::new()));
        let observed_calls = calls.clone();
        let observed_models = models.clone();
        let label = label.to_string();
        let app = Router::new().route(
            "/v1/models/{model_action}",
            post(
                move |axum::extract::Path(model_action): axum::extract::Path<String>,
                      Json(request): Json<Value>| {
                    let calls = observed_calls.clone();
                    let models = observed_models.clone();
                    let label = label.clone();
                    async move {
                        calls.fetch_add(1, Ordering::SeqCst);
                        models.lock().unwrap().push(
                            model_action
                                .strip_suffix(":generateContent")
                                .unwrap()
                                .to_string(),
                        );
                        let parts = request["contents"][0]["parts"].as_array().unwrap();
                        assert!(parts.iter().any(|part| {
                            part["inlineData"]["mimeType"] == "image/png"
                                && part["inlineData"]["data"]
                                    .as_str()
                                    .is_some_and(|data| !data.is_empty())
                        }));
                        Json(json!({
                            "candidates": [{"content": {"role": "model", "parts": [{
                                "text": json!({
                                    "type": "visual_observation", "schema": "visual_observation.v1",
                                    "summary": label, "uncertainties": [],
                                }).to_string()
                            }]}, "finishReason": "STOP"}],
                            "usageMetadata": {"promptTokenCount": 10, "candidatesTokenCount": 10},
                        }))
                    }
                },
            ),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self {
            url,
            calls,
            models,
            task,
        }
    }

    async fn new_deepseek() -> Self {
        let calls = Arc::new(AtomicUsize::new(0));
        let models = Arc::new(StdMutex::new(Vec::new()));
        let observed_calls = calls.clone();
        let observed_models = models.clone();
        let app = Router::new().route(
            "/v1/messages",
            post(move |Json(request): Json<Value>| {
                let calls = observed_calls.clone();
                let models = observed_models.clone();
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    models
                        .lock()
                        .unwrap()
                        .push(request["model"].as_str().unwrap().into());
                    assert_eq!(request["stream"], true);
                    assert!(request.get("tool_choice").is_none());
                    assert!(request.get("thinking").is_none());
                    assert!(request["tools"].as_array().is_none_or(Vec::is_empty));
                    assert!(request["messages"][0]["content"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|part| part["type"] == "image" && part["source"]["type"] == "base64"));
                    let text = json!({
                        "type": "visual_observation", "schema": "visual_observation.v1",
                        "summary": "DeepSeek image sample", "uncertainties": [],
                    })
                    .to_string();
                    let events = [
                        json!({"type": "message_start", "message": {
                            "id": "vision-test", "type": "message", "role": "assistant",
                            "model": request["model"], "content": [],
                            "usage": {"input_tokens": 1, "output_tokens": 0}
                        }}),
                        json!({"type": "content_block_start", "index": 0,
                                "content_block": {"type": "text", "text": ""}}),
                        json!({"type": "content_block_delta", "index": 0,
                                "delta": {"type": "text_delta", "text": text}}),
                        json!({"type": "content_block_stop", "index": 0}),
                        json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"},
                                "usage": {"output_tokens": 1}}),
                        json!({"type": "message_stop"}),
                    ];
                    let body = events
                        .iter()
                        .map(|event| {
                            format!(
                                "event: {}\ndata: {event}\n\n",
                                event["type"].as_str().unwrap()
                            )
                        })
                        .collect::<String>();
                    ([("content-type", "text/event-stream")], body)
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self {
            url,
            calls,
            models,
            task,
        }
    }

    fn count(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

async fn vision_runtime(server: &VisionServer) -> (TempDir, RuntimeHost, RuntimeHandle) {
    vision_runtime_for_url(&server.url).await
}

async fn vision_runtime_for_url(base_url: &str) -> (TempDir, RuntimeHost, RuntimeHandle) {
    let home = tempdir().unwrap();
    std::fs::write(
        home.path().join("config.json"),
        r#"{"model":{"default":"ollama/vision-a"}}"#,
    )
    .unwrap();
    let mut config = {
        let _guard = crate::test_env::lock_env();
        AppConfig::load_with_home(Some(home.path().to_path_buf())).unwrap()
    };
    config.default_model = ModelRouteRef::parse_compatible("ollama/vision-a").unwrap();
    config.vision_model = Some(config.default_model.clone());
    config.vision_candidate_models.clear();
    config.fallback_models.clear();
    config.default_agent_id = "default".to_string();
    config.workspace_dir = home.path().join("workspace");
    std::fs::create_dir_all(&config.workspace_dir).unwrap();
    let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
    png.extend_from_slice(&1_u32.to_be_bytes());
    png.extend_from_slice(&1_u32.to_be_bytes());
    png.extend_from_slice(&[8, 6, 0, 0, 0]);
    std::fs::write(config.workspace_dir.join("sample.png"), png).unwrap();
    let provider_id = ProviderId::parse("ollama").unwrap();
    config.providers.retain(|id, _| id == &provider_id);
    let provider = config.providers.get_mut(&provider_id).unwrap();
    provider.transport = ProviderTransportKind::OpenAiChatCompletions;
    provider.base_url = base_url.to_string();
    provider.auth.source = CredentialSource::None;
    provider.auth.kind = CredentialKind::None;
    provider.credential = None;
    for (model, image_input) in [("vision-a", true), ("vision-b", true), ("text-only", false)] {
        config.validated_model_overrides.insert(
            ModelRef::parse(&format!("ollama/{model}")).unwrap(),
            ModelRuntimeOverride {
                capabilities: Some(ModelCapabilityOverride {
                    agent_turn: Some(true),
                    image_input: Some(image_input),
                    ..Default::default()
                }),
                ..Default::default()
            },
        );
    }
    let host = RuntimeHost::new(config).unwrap();
    let runtime = host.default_runtime().await.unwrap();
    (home, host, runtime)
}

fn update_snapshot(runtime: &RuntimeHandle, update: impl FnOnce(&mut ConfigSnapshot)) {
    let mut snapshot = (*runtime.inner.config_snapshot.load_full()).clone();
    update(&mut snapshot);
    runtime.inner.config_snapshot.store(Arc::new(snapshot));
}

async fn observe(
    runtime: &RuntimeHandle,
    home: &TempDir,
    model: Option<&str>,
) -> Result<ViewImageResult> {
    let mut input = json!({
        "path": home.path().join("workspace/sample.png"),
        "prompt": "Describe the image",
    });
    if let Some(model) = model {
        input["model"] = json!(model);
    }
    let result = view_image::execute(
        runtime,
        "default",
        &AuthorityClass::OperatorInstruction,
        &input,
    )
    .await?;
    Ok(serde_json::from_value(result.envelope.result.unwrap())?)
}

#[tokio::test]
async fn auxiliary_inference_inherits_the_runtime_provider_session() {
    struct SessionCheckingProvider(crate::provider::ProviderSessionId);
    #[async_trait::async_trait]
    impl AgentProvider for SessionCheckingProvider {
        async fn complete_turn(
            &self,
            request: ProviderTurnRequest,
        ) -> Result<crate::provider::ProviderTurnResponse> {
            assert_eq!(request.provider_session_id.as_ref(), Some(&self.0));
            StubProvider::new("session checked")
                .complete_turn(request)
                .await
        }
    }

    let server = VisionServer::new("unused", StatusCode::OK).await;
    let (_home, _host, runtime) = vision_runtime(&server).await;
    let provider: Arc<dyn AgentProvider> = Arc::new(SessionCheckingProvider(
        runtime.inner.provider_session_id.clone(),
    ));
    let mut prepared = runtime.prepare_view_image_observation(None).await.unwrap();
    prepared.provider = provider.clone();
    let text = runtime
        .generate_view_image_observation(&prepared, "Inspect", "image/png", b"synthetic image")
        .await
        .unwrap();
    assert_eq!(text, "session checked");
    *runtime.inner.provider.write().await = provider;
    let text = runtime
        .run_subagent_prompt(
            "default",
            "Reply briefly",
            &AuthorityClass::OperatorInstruction,
        )
        .await
        .unwrap();
    assert_eq!(text, "session checked");
    assert_eq!(server.count(), 0);
}

#[tokio::test]
async fn view_image_native_gemini_observation_and_cache_follow_selected_route() {
    let server = VisionServer::new_gemini("native Gemini sample").await;
    let (home, _host, runtime) = vision_runtime(&server).await;
    update_snapshot(&runtime, |snapshot| {
        let endpoint = &mut snapshot.model_catalog.provider_endpoints[0].runtime_config;
        endpoint.transport = ProviderTransportKind::GeminiGenerateContent;
        endpoint.credential = Some("gemini-test-key".into());
    });
    let first = observe(&runtime, &home, Some("ollama/vision-a"))
        .await
        .unwrap();
    assert_eq!(first.observation.summary, "native Gemini sample");
    assert!(!first.cache_hit);
    let cached = observe(&runtime, &home, Some("ollama/vision-a"))
        .await
        .unwrap();
    assert!(cached.cache_hit);
    assert_eq!(server.count(), 1);
    let automatic = observe(&runtime, &home, None).await.unwrap();
    assert!(automatic.cache_hit);
    let other_route = observe(&runtime, &home, Some("ollama/vision-b"))
        .await
        .unwrap();
    assert!(!other_route.cache_hit);
    assert_eq!(server.count(), 2);
    assert_eq!(*server.models.lock().unwrap(), ["vision-a", "vision-b"]);
    let error = observe(&runtime, &home, Some("ollama/text-only"))
        .await
        .unwrap_err();
    assert_eq!(
        crate::tool::tool_error_from_anyhow(&error).kind,
        "media_capability_mismatch"
    );
    assert_eq!(server.count(), 2);
}

#[tokio::test]
async fn media_defaults_follow_current_fallback_without_changing_selection() {
    let server = VisionServer::new("unused", StatusCode::OK).await;
    let (_home, _host, runtime) = vision_runtime(&server).await;
    update_snapshot(&runtime, |snapshot| {
        let catalog = &mut snapshot.model_catalog;
        catalog.vision_model = None;
        for endpoint in &mut catalog.provider_endpoints {
            endpoint.runtime_config.transport = ProviderTransportKind::OpenAiResponses;
        }
        for model in ["vision-a", "vision-b"] {
            catalog
                .model_overrides
                .get_mut(&ModelRef::parse(&format!("ollama/{model}")).unwrap())
                .unwrap()
                .capabilities
                .as_mut()
                .unwrap()
                .image_generation = Some(true);
        }
    });
    let primary = ModelRouteRef::parse_compatible("ollama/vision-a").unwrap();
    let fallback = ModelRouteRef::parse_compatible("ollama/vision-b").unwrap();
    let defaults = runtime.media_tool_defaults(None).await.unwrap();
    assert_eq!(
        defaults.view_image.as_deref(),
        Some(primary.as_string().as_str())
    );
    assert_eq!(
        defaults.generate_image.as_deref(),
        Some(primary.as_string().as_str())
    );
    *runtime.inner.turn_fallback_model.write().await = Some(fallback.clone());
    let defaults = runtime.media_tool_defaults(None).await.unwrap();
    assert_eq!(
        defaults.view_image.as_deref(),
        Some(fallback.as_string().as_str())
    );
    assert_eq!(
        defaults.generate_image.as_deref(),
        Some(fallback.as_string().as_str())
    );
    let pending = runtime.media_tool_defaults(Some(&primary)).await.unwrap();
    assert_eq!(
        pending.view_image.as_deref(),
        Some(primary.as_string().as_str())
    );
    assert_eq!(
        pending.generate_image.as_deref(),
        Some(primary.as_string().as_str())
    );
    assert_eq!(
        *runtime.inner.turn_fallback_model.read().await,
        Some(fallback)
    );
    assert_eq!(server.count(), 0);
}

#[tokio::test]
async fn view_image_single_call_selection_is_concurrent_and_default_compatible() {
    let server = VisionServer::new("visible sample", StatusCode::OK).await;
    let (home, _host, runtime) = vision_runtime(&server).await;
    let default = observe(&runtime, &home, None).await.unwrap();
    assert!(!default.cache_hit);
    assert_eq!(
        default.vision_selection.selection_source.as_deref(),
        Some("vision_default")
    );
    let (legacy, other) = tokio::join!(
        observe(&runtime, &home, Some("ollama/vision-a")),
        observe(&runtime, &home, Some("ollama@default/vision-b")),
    );
    let legacy = legacy.unwrap();
    let other = other.unwrap();
    assert!(legacy.cache_hit);
    assert_eq!(
        legacy.observation.generated_by,
        default.observation.generated_by
    );
    assert_eq!(
        legacy.vision_selection.requested_model.as_deref(),
        Some("ollama@default/vision-a")
    );
    assert_eq!(
        other.observation.generated_by.resolved_model.as_deref(),
        Some("ollama@default/vision-b")
    );
    assert!(!other.cache_hit);
    assert_eq!(server.count(), 2);
    let selected = runtime
        .current_view_image_vision_route_selection()
        .await
        .unwrap();
    assert_eq!(
        selected.selected_route.unwrap().as_string(),
        "ollama@default/vision-a"
    );
    assert!(runtime
        .agent_state()
        .await
        .unwrap()
        .model_override
        .is_none());
    assert!(runtime.inner.turn_fallback_model.read().await.is_none());
    assert_eq!(*server.models.lock().unwrap(), vec!["vision-a", "vision-b"]);
}

#[tokio::test]
async fn view_image_cache_isolates_same_model_endpoints_and_base_url_changes() {
    let first = VisionServer::new("first endpoint", StatusCode::OK).await;
    let second = VisionServer::new("second endpoint", StatusCode::OK).await;
    let (home, _host, runtime) = vision_runtime(&first).await;
    let original = observe(&runtime, &home, None).await.unwrap();
    update_snapshot(&runtime, |snapshot| {
        let mut endpoint = snapshot.model_catalog.provider_endpoints[0].clone();
        endpoint.endpoint = ProviderEndpointId::parse("secondary").unwrap();
        endpoint.runtime_config.route_endpoint = endpoint.endpoint.clone();
        snapshot.model_catalog.provider_endpoints.push(endpoint);
    });
    let secondary = observe(&runtime, &home, Some("ollama@secondary/vision-a"))
        .await
        .unwrap();
    assert!(!secondary.cache_hit);
    assert_eq!(
        secondary.observation.generated_by.resolved_model.as_deref(),
        Some("ollama@secondary/vision-a")
    );
    assert_eq!(
        first.count(),
        2,
        "same URL is not a substitute for endpoint identity"
    );
    let pinned = runtime
        .prepare_view_image_observation(Some("ollama/vision-a"))
        .await
        .unwrap();
    update_snapshot(&runtime, |snapshot| {
        snapshot.model_catalog.provider_endpoints[0]
            .runtime_config
            .base_url = second.url.clone();
    });
    let changed = observe(&runtime, &home, Some("ollama/vision-a"))
        .await
        .unwrap();
    assert!(!changed.cache_hit);
    assert_eq!(changed.observation.summary, "second endpoint");
    assert_eq!(
        changed.observation.generated_by.resolved_model,
        original.observation.generated_by.resolved_model
    );
    assert_eq!(second.count(), 1);
    let bytes = std::fs::read(home.path().join("workspace/sample.png")).unwrap();
    let text = runtime
        .generate_view_image_observation(&pinned, "Inspect", "image/png", &bytes)
        .await
        .unwrap();
    assert!(
        text.contains("first endpoint"),
        "in-flight requests retain their validated provider"
    );
    assert_eq!(first.count(), 3);
    assert_eq!(second.count(), 1);
    assert!(
        observe(&runtime, &home, Some("ollama/vision-a"))
            .await
            .unwrap()
            .cache_hit
    );
}

#[tokio::test]
async fn view_image_explicit_preflight_rejects_before_inference_and_before_cache() {
    let server = VisionServer::new("cached sample", StatusCode::OK).await;
    let (home, _host, runtime) = vision_runtime(&server).await;
    for expected_requests in 0..=1 {
        if expected_requests > 0 {
            observe(&runtime, &home, None).await.unwrap();
        }
        for (model, kind) in [
            ("", "invalid_tool_input"),
            ("bad-ref", "invalid_tool_input"),
            ("ollama@missing/vision-a", "model_route_unavailable"),
            (
                "missing-provider@default/vision-a",
                "model_route_unavailable",
            ),
            ("ollama@default/text-only", "media_capability_mismatch"),
        ] {
            let error = observe(&runtime, &home, Some(model)).await.unwrap_err();
            let error = crate::tool::tool_error_from_anyhow(&error);
            assert_eq!(error.kind, kind, "{model}");
            if kind != "invalid_tool_input" {
                let details = error.details.unwrap();
                assert_eq!(details["requested_model"], model);
                assert_eq!(details["selection_source"], "explicit_call");
                assert_eq!(details["primary_provider"], "ollama");
                assert_eq!(details["primary_model"], "vision-a");
                for field in [
                    "requested_model",
                    "selection_source",
                    "primary_provider",
                    "primary_model",
                ] {
                    assert_eq!(
                        details[field], details["selection"][field],
                        "{model}: {field}",
                    );
                }
                if kind == "model_route_unavailable" {
                    assert_eq!(details["reason"], "endpoint_unavailable");
                    if model == "missing-provider@default/vision-a" {
                        assert_eq!(
                            details["candidates"][0]["reason"],
                            "model_lacks_image_input",
                        );
                    }
                }
            }
            assert_eq!(server.count(), expected_requests, "{model}");
        }
    }
    update_snapshot(&runtime, |snapshot| {
        snapshot.model_catalog.provider_endpoints[0]
            .runtime_config
            .transport = ProviderTransportKind::AiEvaluationModel;
    });
    let error = observe(&runtime, &home, Some("ollama/vision-a"))
        .await
        .unwrap_err();
    assert_eq!(
        crate::tool::tool_error_from_anyhow(&error).kind,
        "media_capability_mismatch"
    );
    update_snapshot(&runtime, |snapshot| {
        let endpoint = &mut snapshot.model_catalog.provider_endpoints[0].runtime_config;
        endpoint.transport = ProviderTransportKind::OpenAiChatCompletions;
        endpoint.auth.source = CredentialSource::Env;
        endpoint.auth.kind = CredentialKind::ApiKey;
        endpoint.credential = None;
    });
    let error = observe(&runtime, &home, Some("ollama/vision-a"))
        .await
        .unwrap_err();
    let error = crate::tool::tool_error_from_anyhow(&error);
    assert_eq!(error.kind, "model_route_unavailable");
    assert_eq!(error.details.unwrap()["reason"], "credentials_unavailable");
    let error = observe(&runtime, &home, None).await.unwrap_err();
    let error = crate::tool::tool_error_from_anyhow(&error);
    assert_eq!(error.kind, "vision_adapter_unavailable");
    let details = error.details.unwrap();
    assert_eq!(details["reason"], "credentials_unavailable");
    assert!(details["requested_model"].is_null());
    assert_eq!(details["selection_source"], "vision_default");
    for field in [
        "requested_model",
        "selection_source",
        "primary_provider",
        "primary_model",
    ] {
        assert_eq!(details[field], details["selection"][field], "{field}");
    }
    assert_eq!(
        server.count(),
        1,
        "a cached observation cannot bypass credential validation"
    );
}

#[tokio::test]
async fn view_image_explicit_provider_rejection_never_uses_default_route() {
    let primary = VisionServer::new("default", StatusCode::OK).await;
    let rejected = VisionServer::new("rejected", StatusCode::BAD_REQUEST).await;
    let (home, _host, runtime) = vision_runtime(&primary).await;
    update_snapshot(&runtime, |snapshot| {
        let mut endpoint = snapshot.model_catalog.provider_endpoints[0].clone();
        endpoint.endpoint = ProviderEndpointId::parse("rejected").unwrap();
        endpoint.runtime_config.route_endpoint = endpoint.endpoint.clone();
        endpoint.runtime_config.base_url = rejected.url.clone();
        snapshot.model_catalog.provider_endpoints.push(endpoint);
    });
    let error = observe(&runtime, &home, Some("ollama@rejected/vision-b"))
        .await
        .unwrap_err();
    let error = crate::tool::tool_error_from_anyhow(&error);
    assert_eq!(error.kind, "vision_observation_failed");
    let details = error.details.unwrap();
    assert_eq!(
        details["selection"]["resolved_model"],
        "ollama@rejected/vision-b"
    );
    assert_eq!(details["provider_failure"]["kind"], "contract_error");
    assert_eq!(rejected.count(), 1);
    assert_eq!(primary.count(), 0);
}

#[tokio::test]
async fn view_image_provider_contract_failures_advance_on_the_next_call() {
    for correction_retry in [false, true] {
        let rejected = VisionServer::new_scripted(
            "sk-review-canary is invalid; 'sk-quoted-canary' is invalid",
            StatusCode::BAD_REQUEST,
            correction_retry,
        )
        .await;
        let healthy = VisionServer::new("healthy", StatusCode::OK).await;
        let (home, _host, runtime) = vision_runtime(&rejected).await;
        update_snapshot(&runtime, |snapshot| {
            let mut endpoint = snapshot.model_catalog.provider_endpoints[0].clone();
            endpoint.endpoint = ProviderEndpointId::parse("healthy").unwrap();
            endpoint.runtime_config.route_endpoint = endpoint.endpoint.clone();
            endpoint.runtime_config.base_url = healthy.url.clone();
            snapshot.model_catalog.provider_endpoints.push(endpoint);
            snapshot.model_catalog.vision_model = None;
            snapshot.model_catalog.vision_candidate_models = vec![
                ModelRouteRef::parse_compatible("ollama/vision-a").unwrap(),
                ModelRouteRef::parse_compatible("ollama@healthy/vision-b").unwrap(),
            ];
        });
        for count in 1..=2 {
            let error = observe(&runtime, &home, None).await.unwrap_err();
            let error = crate::tool::tool_error_from_anyhow(&error);
            let rendered = error.render();
            assert!(!rendered.contains("sk-review-canary"));
            assert!(!rendered.contains("sk-quoted-canary"));
            let details = error.details.unwrap();
            assert!(details["provider_error"]
                .as_str()
                .unwrap()
                .contains("invalid"));
            assert_eq!(details["failure_stage"], "provider_generation");
            assert_eq!(
                details.get("initial_validation_error").is_some(),
                correction_retry,
            );
            assert_eq!(
                details["candidate_health"]["consecutive_protocol_failures"],
                count
            );
            assert_eq!(details["candidate_health"]["circuit_open"], count == 2);
            assert_eq!(
                rejected.count(),
                count * if correction_retry { 2 } else { 1 }
            );
            assert_eq!(
                healthy.count(),
                0,
                "never dispatch a hidden same-call fallback"
            );
        }
        let result = observe(&runtime, &home, None).await.unwrap();
        assert_eq!(result.observation.summary, "healthy");
        assert_eq!(
            result.vision_selection.resolved_model.as_deref(),
            Some("ollama@healthy/vision-b")
        );
        assert_eq!(rejected.count(), if correction_retry { 4 } else { 2 });
        assert_eq!(healthy.count(), 1);
    }
}

#[tokio::test]
async fn view_image_explicit_provider_failure_cools_without_fallback() {
    let server = VisionServer::new("rejected", StatusCode::BAD_REQUEST).await;
    let (home, _host, runtime) = vision_runtime(&server).await;
    for _ in 0..2 {
        let error = observe(&runtime, &home, Some("ollama/vision-a"))
            .await
            .unwrap_err();
        assert_eq!(
            crate::tool::tool_error_from_anyhow(&error).kind,
            "vision_observation_failed"
        );
    }
    let error = observe(&runtime, &home, Some("ollama/vision-a"))
        .await
        .unwrap_err();
    assert_eq!(
        crate::tool::tool_error_from_anyhow(&error).details.unwrap()["reason"],
        "selected_route_cooling"
    );
    assert_eq!(server.count(), 2);
    assert!(runtime
        .inner
        .view_image_candidate_health
        .lock()
        .await
        .failures
        .is_empty());
}

#[tokio::test]
async fn view_image_retryable_provider_errors_do_not_change_health() {
    let (_home, _host, runtime) = vision_runtime_for_url("http://127.0.0.1:9/v1").await;
    let selection = runtime
        .current_view_image_vision_route_selection()
        .await
        .unwrap();
    let error = crate::provider::provider_transport_error_with_code(
        crate::provider::ProviderFailureClassification {
            kind: crate::provider::ProviderFailureKind::RateLimited,
            disposition: crate::provider::RetryDisposition::Retryable,
        },
        None,
        None,
        None,
        "rate limited",
    );
    for _ in 0..3 {
        assert!(runtime
            .record_view_image_candidate_provider_failure(&selection, &error)
            .await
            .is_none());
    }
    let health = runtime.inner.view_image_candidate_health.lock().await;
    assert!(health.failures.is_empty());
    assert!(health.explicit_failures.is_empty());
}

#[tokio::test]
async fn view_image_deepseek_messages_preserves_images_without_forced_schema_tool() {
    let server = VisionServer::new_deepseek().await;
    let (home, _host, runtime) = vision_runtime(&server).await;
    update_snapshot(&runtime, |snapshot| {
        let config = &mut snapshot.model_catalog.provider_endpoints[0].runtime_config;
        config.route_provider = ProviderId::parse("deepseek").unwrap();
        config.transport = ProviderTransportKind::AnthropicMessages;
        config.base_url = server.url.trim_end_matches("/v1").to_string();
    });
    let prepared = runtime
        .prepare_view_image_observation(Some("ollama/vision-a"))
        .await
        .unwrap();
    assert!(prepared.response_format.is_none());
    let result = observe(&runtime, &home, Some("ollama/vision-a"))
        .await
        .unwrap();
    assert_eq!(result.observation.summary, "DeepSeek image sample");
    assert_eq!(server.count(), 1);
    assert!(
        observe(&runtime, &home, Some("ollama/vision-a"))
            .await
            .unwrap()
            .cache_hit
    );
    let snap = runtime.inner.config_snapshot.load();
    let mut config = snap.model_catalog.provider_endpoints[0]
        .runtime_config
        .clone();
    config.transport = ProviderTransportKind::OpenAiChatCompletions;
    assert!(
        view_image_response_format(&config).is_some(),
        "do not globally disable schema output for DeepSeek"
    );
    config.transport = ProviderTransportKind::AnthropicMessages;
    config.route_provider = ProviderId::parse("anthropic").unwrap();
    assert!(
        view_image_response_format(&config).is_some(),
        "keep other Messages routes unchanged"
    );
}

#[tokio::test]
async fn view_image_explicit_cooldown_cannot_be_bypassed_by_cached_observation() {
    let server = VisionServer::new("cached sample", StatusCode::OK).await;
    let (home, _host, runtime) = vision_runtime(&server).await;
    observe(&runtime, &home, None).await.unwrap();
    let prepared = runtime
        .prepare_view_image_observation(Some("ollama/vision-a"))
        .await
        .unwrap();
    runtime
        .record_view_image_candidate_protocol_failure(&prepared.route_selection)
        .await;
    runtime
        .record_view_image_candidate_protocol_failure(&prepared.route_selection)
        .await;
    let error = observe(&runtime, &home, Some("ollama/vision-a"))
        .await
        .unwrap_err();
    let error = crate::tool::tool_error_from_anyhow(&error);
    assert_eq!(error.details.unwrap()["reason"], "selected_route_cooling");
    assert_eq!(server.count(), 1);
    assert!(observe(&runtime, &home, None).await.unwrap().cache_hit);
    runtime
        .inner
        .view_image_candidate_health
        .lock()
        .await
        .explicit_failures
        .clear();
    let automatic = runtime
        .current_view_image_vision_route_selection()
        .await
        .unwrap();
    runtime
        .record_view_image_candidate_protocol_failure(&automatic)
        .await;
    runtime
        .record_view_image_candidate_protocol_failure(&automatic)
        .await;
    let error = observe(&runtime, &home, Some("ollama/vision-a"))
        .await
        .unwrap_err();
    assert_eq!(
        crate::tool::tool_error_from_anyhow(&error).details.unwrap()["reason"],
        "selected_route_cooling",
        "an explicit request cannot bypass an existing automatic-route cooldown",
    );
    assert_eq!(server.count(), 1);
}
