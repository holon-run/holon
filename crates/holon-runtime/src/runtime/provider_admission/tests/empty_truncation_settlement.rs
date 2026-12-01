use super::*;
use crate::provider::{
    AgentProvider, ContinuationScopeId, ConversationMessage,
    OpenAiChatCompletionsProvider as ChatProvider, ProviderTurnRequest,
};
use crate::runtime_db::provider_admission::MAX_REQUESTS;

/// A real HTTP stand-in that answers each send with a real OpenAI Responses
/// body, so the provider parses it into a `ProviderTurnResponse` itself.
struct TruncationServer {
    url: String,
    calls: Arc<std::sync::atomic::AtomicUsize>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for TruncationServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[derive(Clone, Copy)]
enum Case {
    /// The first send is truncated with no content, the second one delivers text.
    EmptyThenText,
    /// Every send is an empty truncation, so the recovery budget exhausts.
    AlwaysEmpty,
    /// The first send is a real 429.
    RateLimitedFirst,
}

impl TruncationServer {
    async fn start(case: Case) -> Self {
        use axum::{http::StatusCode, response::IntoResponse, routing::post, Json, Router};
        use std::sync::atomic::{AtomicUsize, Ordering};

        let calls = Arc::new(AtomicUsize::new(0));
        let observed = calls.clone();
        let app = Router::new().fallback(post(move |Json(body): Json<serde_json::Value>| {
            let observed = observed.clone();
            async move {
                let number = observed.fetch_add(1, Ordering::SeqCst);
                // The in-turn continuation carries this prompt.
                let continuation = body.to_string().contains("Output token limit hit");
                if matches!(case, Case::RateLimitedFirst) && number == 0 {
                    return (
                        StatusCode::TOO_MANY_REQUESTS,
                        [("retry-after", "120")],
                        Json(serde_json::json!({
                            "error": {
                                "message": "quota exhausted",
                                "type": "rate_limit_exceeded",
                                "code": "rate_limit_exceeded"
                            }
                        })),
                    )
                        .into_response();
                }
                let truncated = match case {
                    Case::AlwaysEmpty => true,
                    Case::EmptyThenText => !continuation,
                    Case::RateLimitedFirst => true,
                };
                let (text, finish_reason, completion_tokens) = if truncated {
                    // Truncated before any text was produced.
                    ("", "length", 0u64)
                } else {
                    ("deliverable report", "stop", 4u64)
                };
                Json(serde_json::json!({
                    "id": format!("chatcmpl-{number}"),
                    "object": "chat.completion",
                    "choices": [{
                        "index": 0,
                        "message": {"role": "assistant", "content": text},
                        "finish_reason": finish_reason
                    }],
                    "usage": {"prompt_tokens": 12, "completion_tokens": completion_tokens}
                }))
                .into_response()
            }
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self { url, calls, task }
    }
}

fn admission_config(home: &std::path::Path, url: &str) -> AppConfig {
    let mut config = config_with_urls(home, [url, "http://127.0.0.1:1/v1"]);
    for provider in [ProviderId::openai(), ProviderId::anthropic()] {
        let endpoint = config.providers.get_mut(&provider).unwrap();
        endpoint.credential = None;
        endpoint.auth.kind = crate::config::CredentialKind::None;
        endpoint.auth.source = crate::config::CredentialSource::None;
    }
    config
}

fn admission_runtime(home: &std::path::Path, url: &str) -> RuntimeHandle {
    open_runtime(home, admission_config(home, url))
}

/// The same resolved config both the admission chain and the provider use.
fn runtime_config(runtime: &RuntimeHandle) -> AppConfig {
    runtime
        .inner
        .config_snapshot
        .load()
        .provider_reconfig
        .as_ref()
        .unwrap()
        .config
        .clone()
}

fn request(admission: &Arc<ProviderTurnAdmission>) -> ProviderTurnRequest {
    let mut request = ProviderTurnRequest::plain(
        "operator turn",
        vec![ConversationMessage::UserText("write the report".into())],
        Vec::new(),
    );
    request.continuation_scope_id = ContinuationScopeId::new("empty-truncation");
    request.dispatch_guard = Some(admission.clone());
    request
}

fn continuation(
    request: &ProviderTurnRequest,
    response: &ProviderTurnResponse,
) -> ProviderTurnRequest {
    let mut next = request.clone();
    next.conversation.extend([
        ConversationMessage::AssistantBlocks(response.blocks.clone()),
        ConversationMessage::UserText(
            "Output token limit hit. Continue exactly where you left off.".into(),
        ),
    ]);
    next
}

async fn schedule_operator_turn(runtime: &RuntimeHandle) -> Arc<ProviderTurnAdmission> {
    runtime.enqueue(operator()).await.unwrap();
    let RunLoopPoll::Message(scheduled) = SchedulerDecisionExecutor::new(runtime)
        .poll()
        .await
        .unwrap()
    else {
        panic!("operator input must be admitted");
    };
    let admission = scheduled.dispatch_plan.provider_admission.unwrap();
    assert_eq!(
        admission.episode().unwrap().kind,
        ProviderRecoveryBudgetKind::Operator
    );
    admission
}

/// Mirror the runtime's guard-error pipeline: the local denial context is
/// attached by `local_provider_dispatch_error`, never by the transport.
async fn local_dispatch_denial(runtime: &RuntimeHandle, error: anyhow::Error) -> anyhow::Error {
    runtime.local_provider_dispatch_error(error).await
}

/// Only the operator epoch of this key settled without a failure; a follow-up
/// epoch that admission keys differently is not part of this assertion.
fn assert_no_failure_rows_outside_operator_epoch(runtime: &RuntimeHandle, episode_key: &str) {
    let rows = runtime
        .runtime_db()
        .with_read(|connection| {
            let mut statement = connection.prepare(
                "SELECT r.outcome, e.budget_kind FROM provider_recovery_requests r
                 JOIN provider_recovery_episodes e ON e.episode_key = r.episode_key
                 WHERE r.episode_key = ?1 AND r.outcome IS NOT NULL",
            )?;
            let rows = statement.query_map([episode_key], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?;
            Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
        })
        .unwrap();
    let operator_failures = rows
        .iter()
        .filter(|(outcome, kind)| {
            kind == "operator"
                && !matches!(
                    outcome.as_str(),
                    "non_recovery_response" | "available_response"
                )
        })
        .collect::<Vec<_>>();
    assert!(
        operator_failures.is_empty(),
        "empty truncation must not settle as a failure in the operator epoch, got {operator_failures:?}"
    );
}

/// No send in this episode settled as a failure.
fn assert_no_failure_settlement(runtime: &RuntimeHandle, episode_key: &str) {
    let outcomes = settled_outcomes(runtime, episode_key);
    assert!(
        outcomes
            .iter()
            .all(|outcome| outcome == "non_recovery_response" || outcome == "available_response"),
        "empty truncation must not settle as a failure, got {outcomes:?}"
    );
}

fn settled_outcomes(runtime: &RuntimeHandle, episode_key: &str) -> Vec<String> {
    runtime
        .runtime_db()
        .with_read(|connection| {
            let mut statement = connection.prepare(
                "SELECT outcome FROM provider_recovery_requests
                 WHERE episode_key = ?1 AND outcome IS NOT NULL
                 ORDER BY outcome",
            )?;
            let rows = statement.query_map([episode_key], |row| row.get::<_, String>(0))?;
            Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
        })
        .unwrap()
}

fn spawn_runtime<Fut>(name: &'static str, body: impl FnOnce() -> Fut + Send + 'static)
where
    Fut: std::future::Future<Output = ()>,
{
    std::thread::Builder::new()
        .name(name.into())
        .stack_size(8 * 1024 * 1024)
        .spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(body());
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn empty_truncation_settles_without_failure_or_cooldown() {
    spawn_runtime("provider-admission-empty-settle", || async {
        use std::sync::atomic::Ordering;

        let server = TruncationServer::start(Case::EmptyThenText).await;
        let home = tempfile::tempdir().unwrap();
        let runtime = admission_runtime(home.path(), &server.url);
        let admission = schedule_operator_turn(&runtime).await;
        let provider = ChatProvider::from_config(&runtime_config(&runtime), "gpt-5.4").unwrap();
        let first_request = request(&admission);
        let first = provider.complete_turn(first_request.clone()).await.unwrap();
        assert_eq!(server.calls.load(Ordering::SeqCst), 1);
        assert!(
            first.blocks.iter().all(
                |block| !matches!(block, ModelBlock::Text { text } if !text.trim().is_empty())
            ),
            "the empty truncation must carry no usable content: {:?}",
            first.blocks
        );
        // Charged, but not a failure: no failed scope, no cooldown.
        assert_no_failure_settlement(&runtime, &admission.episode_key);
        assert!(runtime
            .runtime_db()
            .provider_admission_blocked(&admission.candidate.scopes, runtime.now())
            .unwrap()
            .is_none());
    });
}

/// A truncated provider response with no usable content is the input the
/// settlement branch classifies; the operator budget is read from the episode.
#[test]
fn empty_truncation_classification_matches_the_truncated_response() {
    let response = ProviderTurnResponse {
        normalized_token_usage: None,
        material: Default::default(),
        blocks: Vec::new(),
        stop_reason: Some("length".into()),
        input_tokens: 12,
        output_tokens: 0,
        cache_usage: None,
        provider_message_id: None,
        provider_request_id: None,
        request_diagnostics: None,
    };
    assert!(is_empty_output_truncation(&response));
    // A text block that survives the transport keeps the available branch.
    let mut with_text = response.clone();
    with_text.blocks = vec![ModelBlock::Text {
        text: "partial".into(),
    }];
    assert!(!is_empty_output_truncation(&with_text));
    // Only text and complete tool calls count as usable content.
    let mut blank = response.clone();
    blank.blocks = vec![ModelBlock::Text { text: "   ".into() }];
    assert!(is_empty_output_truncation(&blank));
    let mut tool = response.clone();
    tool.blocks = vec![ModelBlock::ToolUse {
        id: "call-1".into(),
        name: "exec_command".into(),
        input: serde_json::json!({}),
        kind: crate::provider::ModelToolCallKind::Function,
        provider_data: None,
    }];
    assert!(!is_empty_output_truncation(&tool));
    // Non output-limit stops and context overflow keep the existing handling.
    for stop_reason in [
        "stop",
        "end_turn",
        "tool_use",
        "model_context_window_exceeded",
    ] {
        let mut other = response.clone();
        other.stop_reason = Some(stop_reason.into());
        assert!(
            !is_empty_output_truncation(&other),
            "{stop_reason} must keep the existing classification"
        );
    }
    for stop_reason in ["max_tokens", "max_output_tokens"] {
        let mut truncated = response.clone();
        truncated.stop_reason = Some(stop_reason.into());
        assert!(is_empty_output_truncation(&truncated));
    }
}

#[test]
fn operator_rate_limit_keeps_the_existing_scope_and_cooldown_rules() {
    spawn_runtime("provider-admission-rate-limit-regression", || async {
        use std::sync::atomic::Ordering;

        let server = TruncationServer::start(Case::RateLimitedFirst).await;
        let home = tempfile::tempdir().unwrap();
        let runtime = admission_runtime(home.path(), &server.url);
        let admission = schedule_operator_turn(&runtime).await;
        let provider = ChatProvider::from_config(&runtime_config(&runtime), "gpt-5.4").unwrap();
        let first_request = request(&admission);
        let error = provider
            .complete_turn(first_request.clone())
            .await
            .unwrap_err();
        assert_eq!(
            classify_provider_error(&error).kind,
            ProviderFailureKind::RateLimited
        );
        assert_eq!(server.calls.load(Ordering::SeqCst), 1);
        // A real 40x failure still consumes its own scope.
        assert_eq!(
            settled_outcomes(&runtime, &admission.episode_key),
            vec!["rate_limited".to_string()]
        );
        assert!(runtime
            .runtime_db()
            .provider_admission_blocked(&admission.candidate.scopes, runtime.now())
            .unwrap()
            .is_some());
    });
}
