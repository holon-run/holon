use super::*;
use crate::provider::{
    AgentProvider, ContinuationScopeId, ConversationMessage,
    OpenAiChatCompletionsProvider as ChatProvider, ProviderTurnRequest,
};
use crate::{
    config::ProviderTransportKind,
    runtime::scheduler_executor::ScheduledMessage,
    types::{BriefKind, TurnTerminalKind},
};

/// A real HTTP stand-in that answers each send with an OpenAI Chat Completions
/// body, so the provider parses it into a `ProviderTurnResponse` itself.
struct TruncationServer {
    url: String,
    calls: Arc<std::sync::atomic::AtomicUsize>,
    observed: Arc<Mutex<Vec<ObservedRequest>>>,
    task: tokio::task::JoinHandle<()>,
}

#[test]
fn provider_recovery_durable_budget_applies_with_provider_admission() {
    spawn_runtime("provider-recovery-admitted-root-budget", || async {
        use std::sync::atomic::Ordering;

        let server = TruncationServer::start(Case::Unauthorized).await;
        // Use fresh admission episodes so cooldown/parking cannot decide either
        // boundary. The persistent writer test covers sequential charges and
        // restart; here the real admitted provider must reach that same writer.
        for used in [7, 8] {
            let home = tempfile::tempdir().unwrap();
            let runtime = live_turn_runtime(home.path(), &server.url);
            let (root, scheduled) = claim_operator_turn(&runtime).await;
            assert!(scheduled.dispatch_plan.provider_admission.is_some());
            runtime
                .runtime_db()
                .transaction(|tx| {
                    for index in 0..used {
                        tx.execute(
                            "INSERT INTO provider_recovery_successors
                             (agent_id, root_message_id, source_turn_id, successor_message_id)
                             VALUES ('default', ?1, ?2, ?3)",
                            rusqlite::params![
                                root.id,
                                format!("charged-turn-{index}"),
                                format!("charged-successor-{index}")
                            ],
                        )?;
                    }
                    Ok(())
                })
                .unwrap();
            let before = server.calls.load(Ordering::SeqCst);
            run_claimed_turn(&runtime, scheduled).await;
            assert_eq!(server.calls.load(Ordering::SeqCst), before + 1);
            let state = runtime.agent_state().await.unwrap();
            assert_eq!(
                state.last_turn_terminal.expect("source settled").kind,
                TurnTerminalKind::DeferredToFallback
            );
            assert_eq!(
                runtime.inner.agent.lock().await.queue.len(),
                usize::from(used == 7)
            );
            let events = runtime.storage().read_recent_events(50).unwrap();
            let exhausted = events.iter().find(|event| {
                event.kind == "provider_recovery_budget_exhausted"
                    && event.data["root_message_id"].as_str() == Some(root.id.as_str())
            });
            if used == 7 {
                assert!(exhausted.is_none());
            } else {
                let exhausted = exhausted.expect("ninth successor must be refused");
                assert_eq!(exhausted.data["used"].as_u64(), Some(8));
                assert_eq!(exhausted.data["limit"].as_u64(), Some(8));
            }
        }
    });
}

#[derive(Debug, PartialEq, Eq)]
struct ObservedRequest {
    path: String,
    model: String,
    continuations: usize,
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
    /// Reject the dispatched request without a transport retry.
    Unauthorized,
}

impl TruncationServer {
    async fn start(case: Case) -> Self {
        use axum::{http::StatusCode, response::IntoResponse, routing::post, Json, Router};
        use std::sync::atomic::{AtomicUsize, Ordering};

        let calls = Arc::new(AtomicUsize::new(0));
        let observed = Arc::new(Mutex::new(Vec::new()));
        let call_counter = calls.clone();
        let received = observed.clone();
        let app = Router::new().fallback(post(
            move |uri: axum::http::Uri, Json(body): Json<serde_json::Value>| {
                let calls = call_counter.clone();
                let received = received.clone();
                async move {
                    let number = calls.fetch_add(1, Ordering::SeqCst);
                    let continuations = body["messages"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .filter(|message| {
                            message["role"] == "user"
                                && message["content"]
                                    .to_string()
                                    .contains("Output token limit hit")
                        })
                        .count();
                    received.lock().unwrap().push(ObservedRequest {
                        path: uri.path().to_owned(),
                        model: body["model"].as_str().unwrap().to_owned(),
                        continuations,
                    });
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
                    if matches!(case, Case::Unauthorized) {
                        return (StatusCode::UNAUTHORIZED, "fixture rejected request")
                            .into_response();
                    }
                    let truncated = match case {
                        Case::AlwaysEmpty => true,
                        Case::EmptyThenText => continuations == 0,
                        Case::RateLimitedFirst => true,
                        Case::Unauthorized => unreachable!(),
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
            },
        ));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self {
            url,
            calls,
            observed,
            task,
        }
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

fn live_turn_runtime(home: &std::path::Path, url: &str) -> RuntimeHandle {
    let mut config = admission_config(home, url);
    config.fallback_models.clear();
    config
        .providers
        .get_mut(&ProviderId::openai())
        .unwrap()
        .transport = ProviderTransportKind::OpenAiChatCompletions;
    open_runtime(home, config)
}

async fn claim_operator_turn(runtime: &RuntimeHandle) -> (MessageEnvelope, ScheduledMessage) {
    let input = operator();
    let scheduled = claim_turn(runtime, input.clone()).await;
    (input, scheduled)
}

async fn claim_turn(runtime: &RuntimeHandle, input: MessageEnvelope) -> ScheduledMessage {
    runtime.enqueue(input.clone()).await.unwrap();
    let RunLoopPoll::Message(scheduled) = SchedulerDecisionExecutor::new(runtime)
        .poll()
        .await
        .unwrap()
    else {
        panic!("input must be scheduled");
    };
    assert_eq!(scheduled.message.id, input.id);
    assert!(scheduled.scheduler_decision.model_reentry);
    scheduled
}

async fn run_claimed_turn(runtime: &RuntimeHandle, scheduled: ScheduledMessage) {
    let started = std::time::Instant::now();
    let claimed = scheduled.message.clone();
    let processing = runtime
        .process_message_with_plan_deferred(
            scheduled.message,
            scheduled.dispatch_plan,
            &scheduled.scheduler_decision,
        )
        .await;
    runtime
        .finish_scheduled_message_processing(
            &claimed,
            scheduled.running_state.current_run_id.as_deref().unwrap(),
            started,
            processing,
        )
        .await
        .unwrap();
}

#[derive(Debug)]
struct Charge {
    episode_key: String,
    epoch: i64,
    scopes: String,
    outcome: Option<String>,
    failed_scope: Option<String>,
}

fn charges(runtime: &RuntimeHandle) -> Vec<Charge> {
    runtime
        .runtime_db()
        .with_read(|connection| {
            let mut statement = connection.prepare(
                "SELECT episode_key, epoch, scopes_json, outcome, failed_scope_json
                     FROM provider_recovery_requests ORDER BY rowid",
            )?;
            let rows = statement.query_map([], |row| {
                Ok(Charge {
                    episode_key: row.get(0)?,
                    epoch: row.get(1)?,
                    scopes: row.get(2)?,
                    outcome: row.get(3)?,
                    failed_scope: row.get(4)?,
                })
            })?;
            Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
        })
        .unwrap()
}

fn provider_failure_incident_counts(runtime: &RuntimeHandle) -> [i64; 4] {
    runtime
        .runtime_db()
        .with_read(|connection| {
            // Reservation may create resolved scope rows with zero failures.
            // They are not availability incidents or cooldowns.
            Ok(connection.query_row(
                "SELECT (SELECT COUNT(*) FROM provider_quota_incidents
                           WHERE resolved_at IS NULL OR consecutive_failures > 0 OR next_retry_at IS NOT NULL),
                        (SELECT COUNT(*) FROM provider_transport_incidents
                           WHERE resolved_at IS NULL OR consecutive_failures > 0
                              OR next_retry_at IS NOT NULL OR server_not_before IS NOT NULL),
                        (SELECT COUNT(*) FROM provider_route_throttle_incidents
                           WHERE resolved_at IS NULL OR consecutive_failures > 0
                              OR next_retry_at IS NOT NULL OR server_not_before IS NOT NULL),
                        (SELECT COUNT(*) FROM provider_candidate_incidents
                           WHERE resolved_at IS NULL OR consecutive_failures > 0
                              OR next_retry_at IS NOT NULL OR server_not_before IS NOT NULL)",
                [],
                |row| Ok([row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?]),
            )?)
        })
        .unwrap()
}

async fn assert_clean_operator_truncation_turn(case: Case, expected_requests: usize) {
    let server = TruncationServer::start(case).await;
    let home = tempfile::tempdir().unwrap();
    let runtime = live_turn_runtime(home.path(), &server.url);
    let (input, scheduled) = claim_operator_turn(&runtime).await;
    let admission = scheduled.dispatch_plan.provider_admission.clone().unwrap();
    let first = admission.episode().unwrap();
    assert_eq!(first.kind, ProviderRecoveryBudgetKind::Operator);
    assert_eq!(first.total_requests, 0);
    let incidents = provider_failure_incident_counts(&runtime);
    assert_eq!(incidents, [0; 4]);

    run_claimed_turn(&runtime, scheduled).await;

    let rows = charges(&runtime);
    let turns = runtime.storage().read_recent_turns(8).unwrap();
    let events = runtime.storage().read_recent_events(200).unwrap();
    let requests = server.observed.lock().unwrap();
    let episode = admission.episode().unwrap();
    let diagnostics = || {
        let terminal_failures: Vec<_> = events
            .iter()
            .filter(|event| {
                matches!(
                    event.kind.as_str(),
                    "queue_entry_settled" | "runtime_error" | "turn_terminal_settlement_failed"
                )
            })
            .collect();
        format!("episode={episode:?}, charges={rows:?}, IO={requests:?}, terminals={:?}, failures={terminal_failures:?}",
            turns.iter().map(|turn| &turn.terminal).collect::<Vec<_>>())
    };
    let initial = rows
        .first()
        .unwrap_or_else(|| panic!("first operator dispatch must be charged: {}", diagnostics()));
    assert_eq!(initial.episode_key, first.key());
    assert_eq!(initial.epoch, first.epoch());
    // Must fail here with the historical persisted outcome, not merely for missing continuation.
    assert_eq!(
        initial.outcome.as_deref(),
        Some("non_recovery_response"),
        "first real operator empty-length dispatch outcome"
    );
    assert_eq!(rows.len(), expected_requests, "{}", diagnostics());
    assert_eq!(requests.len(), expected_requests, "{}", diagnostics());
    for (index, (row, request)) in rows.iter().zip(requests.iter()).enumerate() {
        assert_eq!(row.episode_key, first.key());
        assert_eq!(row.epoch, first.epoch() + i64::try_from(index).unwrap());
        assert_eq!(row.scopes, initial.scopes);
        assert!(row.failed_scope.is_none(), "{row:?}");
        assert_eq!(request.continuations, index);
        assert_eq!(request.path, "/v1/chat/completions");
        assert_eq!(request.model, "gpt-5.4");
    }
    assert_eq!(episode.kind, ProviderRecoveryBudgetKind::Network);
    assert_eq!(episode.epoch(), rows.last().unwrap().epoch);
    assert_eq!(episode.total_requests as usize, expected_requests);
    assert!(runtime
        .runtime_db()
        .provider_admission_blocked(&admission.candidate.scopes, runtime.now())
        .unwrap()
        .is_none());
    assert_eq!(provider_failure_incident_counts(&runtime), incidents);

    assert_eq!(turns.len(), 1);
    let turn = &turns[0];
    assert_eq!(
        turn.trigger
            .as_ref()
            .and_then(|trigger| trigger.message_id.as_deref()),
        Some(input.id.as_str())
    );
    assert!(turn.input_message_ids.contains(&input.id));
    for event in events
        .iter()
        .filter(|event| event.kind == "provider_request_started")
    {
        assert_eq!(event.data["turn_id"], turn.turn_id);
    }
    let rounds: Vec<_> = events
        .iter()
        .filter(|event| event.kind == "provider_round_completed")
        .collect();
    assert_eq!(rounds.len(), expected_requests);
    assert_eq!(rounds[0].data["stop_reason"], "length");
    assert_eq!(rounds[0].data["text_char_count"], 0);
    assert_eq!(rounds[0].data["tool_call_count"], 0);
    assert_eq!(
        events
            .iter()
            .filter(|event| event.kind == "max_output_tokens_recovery")
            .count(),
        expected_requests - 1
    );
    assert!(
        !events.iter().any(|event| matches!(
            event.kind.as_str(),
            "provider_dispatch_rejected"
                | "runtime_error"
                | "turn_terminal_settlement_failed"
                | "turn_terminal_brief_settlement_failed"
        )),
        "{}",
        diagnostics()
    );
    assert!(turn.runtime_failure.is_none(), "{}", diagnostics());
    let settlements: Vec<_> = events
        .iter()
        .filter(|event| event.kind == "queue_entry_settled" && event.data["message_id"] == input.id)
        .collect();
    assert_eq!(settlements.len(), 1, "{settlements:?}");
    let exhaustion: Vec<_> = events
        .iter()
        .filter(|event| event.kind == "max_output_tokens_recovery_exhausted")
        .collect();
    let briefs = runtime.storage().read_recent_briefs(10).unwrap();
    let brief = briefs
        .iter()
        .find(|brief| brief.turn_id.as_deref() == Some(turn.turn_id.as_str()))
        .expect("the original Turn must emit a Brief");

    if matches!(case, Case::AlwaysEmpty) {
        assert_eq!(exhaustion.len(), 1);
        assert_eq!(exhaustion[0].data["attempts"], 2);
        assert_eq!(exhaustion[0].data["stop_reason"], "length");
        assert_eq!(
            turn.terminal.as_ref().unwrap().kind,
            TurnTerminalKind::Aborted
        );
        assert_eq!(brief.kind, BriefKind::Failure);
        assert!(brief.text.contains("output recovery was exhausted"));
        assert_ne!(settlements[0].data["reason"], "runtime_error");
        assert_ne!(settlements[0].data["reason"], "terminal_settlement_failed");
    } else {
        assert!(exhaustion.is_empty());
        assert_eq!(rows[1].outcome.as_deref(), Some("available_response"));
        assert_eq!(
            turn.terminal.as_ref().unwrap().kind,
            TurnTerminalKind::Completed
        );
        assert_eq!(settlements[0].data["status"], "processed");
        assert_eq!(brief.text, "deliverable report");
    }
}

#[test]
fn operator_empty_then_text_continues_and_processes_original_input() {
    spawn_runtime("operator-empty-then-text", || {
        assert_clean_operator_truncation_turn(Case::EmptyThenText, 2)
    });
}

#[test]
fn operator_always_empty_exhausts_two_output_continuations() {
    spawn_runtime("operator-always-empty", || {
        assert_clean_operator_truncation_turn(Case::AlwaysEmpty, 3)
    });
}

#[test]
fn network_empty_length_settles_as_other_failure_and_recovers_boundedly() {
    spawn_runtime("network-empty-length-bounded-recovery", || async {
        let server = TruncationServer::start(Case::AlwaysEmpty).await;
        let home = tempfile::tempdir().unwrap();
        let runtime = live_turn_runtime(home.path(), &server.url);
        let input = MessageEnvelope::new(
            "default",
            MessageKind::InternalFollowup,
            MessageOrigin::System {
                subsystem: "test_followup".into(),
            },
            AuthorityClass::RuntimeInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: "continue".into(),
            },
        )
        .with_admission(
            MessageDeliverySurface::RuntimeSystem,
            AdmissionContext::RuntimeOwned,
        );
        let scheduled = claim_turn(&runtime, input).await;
        let admission = scheduled.dispatch_plan.provider_admission.clone().unwrap();
        assert_eq!(
            admission.episode().unwrap().kind,
            ProviderRecoveryBudgetKind::Network
        );
        run_claimed_turn(&runtime, scheduled).await;

        let rows = charges(&runtime);
        assert_eq!(rows.len(), 3, "{rows:?}");
        assert!(
            rows.iter()
                .all(|row| row.outcome.as_deref() == Some("other_failure")),
            "network empty truncation must keep other_failure settlement: {rows:?}"
        );
        let observed = server.observed.lock().unwrap();
        assert_eq!(observed.len(), 3, "{observed:?}");
        assert_eq!(observed[0].continuations, 0);
        assert_eq!(observed[1].continuations, 1);
        assert_eq!(observed[2].continuations, 2);

        let turns = runtime.storage().read_recent_turns(8).unwrap();
        assert_eq!(turns.len(), 1);
        let turn = &turns[0];
        assert_eq!(
            turn.terminal.as_ref().unwrap().kind,
            TurnTerminalKind::Aborted
        );

        let events = runtime.storage().read_recent_events(200).unwrap();
        assert_eq!(
            events
                .iter()
                .filter(|event| event.kind == "max_output_tokens_recovery")
                .count(),
            2
        );
        let exhaustion: Vec<_> = events
            .iter()
            .filter(|event| event.kind == "max_output_tokens_recovery_exhausted")
            .collect();
        assert_eq!(exhaustion.len(), 1);
        assert_eq!(exhaustion[0].data["attempts"], 2);
        assert_eq!(exhaustion[0].data["stop_reason"], "length");
        assert!(!events.iter().any(|event| matches!(
            event.kind.as_str(),
            "terminal_missing_brief_settlement"
                | "turn_terminal_brief_settlement_failed"
                | "runtime_error"
        )));

        let briefs = runtime.storage().read_recent_briefs(10).unwrap();
        let brief = briefs
            .iter()
            .find(|brief| brief.turn_id.as_deref() == Some(turn.turn_id.as_str()))
            .expect("exhausted network empty truncation must emit a failure brief");
        assert_eq!(brief.kind, BriefKind::Failure);
        assert!(brief.text.contains("truncated (length)"));
        assert!(brief.text.contains("output recovery was exhausted"));
    });
}

#[test]
fn operator_empty_truncation_with_pending_dispatch_does_not_advance_epoch() {
    spawn_runtime("operator-empty-with-pending-dispatch", || async {
        let server = TruncationServer::start(Case::EmptyThenText).await;
        let home = tempfile::tempdir().unwrap();
        let runtime = live_turn_runtime(home.path(), &server.url);
        let (input, scheduled) = claim_operator_turn(&runtime).await;
        let admission = scheduled.dispatch_plan.provider_admission.clone().unwrap();
        let first = admission.episode().unwrap();
        assert_eq!(first.kind, ProviderRecoveryBudgetKind::Operator);

        // Model another dispatch whose response is still outstanding. Use the
        // same canonical attempt and the actual atomic admission transaction
        // on a non-overlapping route; no outcome is inserted for that send.
        let other_scope =
            ProviderAdmissionScope::transport("openai", "http://127.0.0.1:1/v1").unwrap();
        assert!(!admission.candidate.scopes.contains(&other_scope));
        let pending = runtime
            .runtime_db()
            .admit_provider_recovery_dispatch_for_attempt(
                &first,
                &[other_scope],
                "pending-independent-dispatch",
                first.candidate_cursor,
                &admission.attempt,
                runtime.now(),
                PROBE_LEASE,
                true,
            )
            .unwrap();
        assert!(
            matches!(pending, ProviderRecoveryDispatchAdmission::Charged { .. }),
            "{pending:?}"
        );
        assert_eq!(charges(&runtime).len(), 1);
        let incidents = provider_failure_incident_counts(&runtime);
        assert_eq!(incidents, [0; 4]);

        run_claimed_turn(&runtime, scheduled).await;

        let rows = charges(&runtime);
        assert_eq!(
            rows.len(),
            2,
            "one prior charge and one Turn charge: {rows:?}"
        );
        assert!(rows.iter().all(|row| row.episode_key == first.key()
            && row.epoch == first.epoch()
            && row.failed_scope.is_none()));
        assert!(rows[0].outcome.is_none());
        assert_eq!(rows[1].outcome.as_deref(), Some("non_recovery_response"));
        let observed = server.observed.lock().unwrap();
        assert_eq!(observed.len(), 1, "{observed:?}");
        assert_eq!(observed[0].continuations, 0);
        let episode = admission.episode().unwrap();
        assert_eq!(episode.epoch(), first.epoch());
        assert_eq!(episode.kind, ProviderRecoveryBudgetKind::Operator);
        assert_ne!(episode.state, ProviderRecoveryBudgetState::Resolved);
        assert_eq!(episode.total_requests, 2);
        assert_eq!(provider_failure_incident_counts(&runtime), incidents);
        assert!(runtime
            .runtime_db()
            .provider_admission_blocked(&admission.candidate.scopes, runtime.now())
            .unwrap()
            .is_none());
        let events = runtime.storage().read_recent_events(200).unwrap();
        assert_eq!(
            events
                .iter()
                .filter(|event| event.kind == "max_output_tokens_recovery")
                .count(),
            1
        );
        let denied = events
            .iter()
            .find(|event| event.kind == "provider_dispatch_rejected")
            .expect("production admission must diagnose the same-scope continuation");
        assert_eq!(denied.data["dispatch_occurred"], false);
        assert_eq!(denied.data["episode_key"], first.key());
        assert_eq!(denied.data["epoch"], first.epoch());
        let cause = ProviderRecoveryDispatchDenial::ScopeAlreadyAttempted;
        assert!(
            [
                LocalDispatchDenial::Dispatch(cause).to_string(),
                LocalDispatchDenial::Reservation(cause).to_string()
            ]
            .iter()
            .any(|reason| denied.data["denial"] == reason.as_str()),
            "{denied:?}"
        );
        assert!(!events
            .iter()
            .any(|event| event.kind == "queue_entry_settled"
                && event.data["message_id"] == input.id
                && event.data["status"] == "processed"));
    });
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

struct ScriptedChatServer {
    url: String,
    observed: Arc<Mutex<Vec<ObservedRequest>>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for ScriptedChatServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl ScriptedChatServer {
    async fn start(responses: Vec<serde_json::Value>) -> Self {
        use axum::{routing::post, Json, Router};
        use std::sync::atomic::{AtomicUsize, Ordering};

        let calls = Arc::new(AtomicUsize::new(0));
        let observed = Arc::new(Mutex::new(Vec::new()));
        let responses = Arc::new(responses);
        let call_counter = calls.clone();
        let received = observed.clone();
        let app = Router::new().fallback(post(
            move |uri: axum::http::Uri, Json(body): Json<serde_json::Value>| {
                let calls = call_counter.clone();
                let received = received.clone();
                let responses = responses.clone();
                async move {
                    let index = calls.fetch_add(1, Ordering::SeqCst);
                    let continuations = body["messages"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .filter(|message| {
                            message["role"] == "user"
                                && message["content"]
                                    .to_string()
                                    .contains("Output token limit hit")
                        })
                        .count();
                    received.lock().unwrap().push(ObservedRequest {
                        path: uri.path().to_owned(),
                        model: body["model"].as_str().unwrap().to_owned(),
                        continuations,
                    });
                    let payload = responses
                        .get(index)
                        .or_else(|| responses.last())
                        .expect("scripted server requires at least one response")
                        .clone();
                    Json(payload)
                }
            },
        ));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self {
            url,
            observed,
            task,
        }
    }
}

fn live_turn_runtime_with_context(
    home: &std::path::Path,
    url: &str,
    context: ContextConfig,
) -> RuntimeHandle {
    let mut config = admission_config(home, url);
    config.fallback_models.clear();
    config
        .providers
        .get_mut(&ProviderId::openai())
        .unwrap()
        .transport = ProviderTransportKind::OpenAiChatCompletions;
    config.validated_model_overrides.insert(
        crate::config::ModelRef::parse("openai/gpt-5.4").unwrap(),
        crate::model_catalog::ModelRuntimeOverride {
            prompt_budget_estimated_tokens: Some(context.prompt_budget_estimated_tokens),
            compaction_trigger_estimated_tokens: Some(context.compaction_trigger_estimated_tokens),
            compaction_keep_recent_estimated_tokens: Some(
                context.compaction_keep_recent_estimated_tokens,
            ),
            ..Default::default()
        },
    );
    open_runtime_with_context(
        home,
        config,
        Arc::new(crate::runtime::clock::SystemClock),
        context,
    )
}

fn issue_5833_empty_length_response() -> serde_json::Value {
    serde_json::json!({
        "id": "chatcmpl-test",
        "object": "chat.completion",
        "created": 1,
        "model": "test",
        "choices": [{
            "index": 0,
            "finish_reason": "length",
            "message": {
                "role": "assistant",
                "content": ""
            }
        }],
        "usage": {
            "prompt_tokens": 60855,
            "completion_tokens": 4681,
            "total_tokens": 65536
        }
    })
}

fn list_work_items_tool_call_response(
    content: Option<&str>,
    finish_reason: &str,
) -> serde_json::Value {
    serde_json::json!({
        "id": "chatcmpl-tool",
        "object": "chat.completion",
        "created": 1,
        "model": "test",
        "choices": [{
            "index": 0,
            "finish_reason": finish_reason,
            "message": {
                "role": "assistant",
                "content": content,
                "tool_calls": [{
                    "id": "call_list_work_items_1",
                    "type": "function",
                    "function": {
                        "name": crate::tool::names::LIST_WORK_ITEMS,
                        "arguments": "{}"
                    }
                }]
            }
        }],
        "usage": {
            "prompt_tokens": 200,
            "completion_tokens": 30,
            "total_tokens": 230
        }
    })
}

fn text_chat_response(text: &str, finish_reason: &str) -> serde_json::Value {
    serde_json::json!({
        "id": "chatcmpl-text",
        "object": "chat.completion",
        "created": 1,
        "model": "test",
        "choices": [{
            "index": 0,
            "finish_reason": finish_reason,
            "message": {
                "role": "assistant",
                "content": text
            }
        }],
        "usage": {
            "prompt_tokens": 120,
            "completion_tokens": 24,
            "total_tokens": 144
        }
    })
}

#[test]
fn multi_round_tool_then_empty_length_truncation_recovers_without_rerunning_tool() {
    spawn_runtime("multi-round-tool-then-empty-length", || async {
        let server = ScriptedChatServer::start(vec![
            list_work_items_tool_call_response(None, "tool_calls"),
            issue_5833_empty_length_response(),
            text_chat_response("Final deliverable report after recovery", "stop"),
        ])
        .await;
        let home = tempfile::tempdir().unwrap();
        let mut context = crate::runtime::tests::support::context_config();
        context.prompt_budget_estimated_tokens = 62_259;
        context.compaction_trigger_estimated_tokens = 52_920;
        context.compaction_keep_recent_estimated_tokens = 20_000;
        let runtime = live_turn_runtime_with_context(home.path(), &server.url, context);
        let (input, scheduled) = claim_operator_turn(&runtime).await;

        run_claimed_turn(&runtime, scheduled).await;

        let observed = server.observed.lock().unwrap();
        assert_eq!(observed.len(), 3, "{observed:?}");
        assert_eq!(observed[0].continuations, 0);
        assert_eq!(observed[1].continuations, 0);
        assert_eq!(observed[2].continuations, 1);

        let events = runtime.storage().read_recent_events(300).unwrap();
        assert_eq!(
            events
                .iter()
                .filter(|event| event.kind == "tool_executed")
                .count(),
            1,
            "completed tool call must not be rerun during empty-truncation recovery"
        );
        let rounds: Vec<_> = events
            .iter()
            .filter(|event| event.kind == "provider_round_completed")
            .collect();
        assert_eq!(rounds.len(), 3);
        assert_eq!(rounds[1].data["stop_reason"], "length");
        assert_eq!(rounds[1].data["input_tokens"], 60855);
        assert_eq!(rounds[1].data["output_tokens"], 4681);
        assert_eq!(rounds[1].data["text_char_count"], 0);
        assert_eq!(rounds[1].data["tool_call_count"], 0);

        let text_only: Vec<_> = events
            .iter()
            .filter(|event| event.kind == "text_only_round_observed")
            .collect();
        assert!(text_only.iter().any(|event| {
            event.data["stop_reason"] == "length"
                && event.data["has_text"] == false
                && event.data["triggered_recovery"] == true
        }));

        let recoveries: Vec<_> = events
            .iter()
            .filter(|event| event.kind == "max_output_tokens_recovery")
            .collect();
        assert_eq!(recoveries.len(), 1);
        assert_eq!(recoveries[0].data["stop_reason"], "length");
        assert_eq!(recoveries[0].data["input_tokens"], 60855);
        assert_eq!(recoveries[0].data["output_tokens"], 4681);
        // The calibrated prompt crosses the soft trigger, but the protected
        // tool tail still fits. Do not force a strict-cap rewrite on retry.
        let retry = events
            .iter()
            .filter(|event| event.kind == "provider_request_finished")
            .max_by_key(|event| event.data["round"].as_u64())
            .unwrap();
        let budget = &retry.data["request_input_budget"];
        assert_eq!(budget["calibration_source"], "previous_actual_input");
        assert!(budget["effective_input_tokens"].as_u64().unwrap() > 52_920);
        assert_eq!(budget["output_headroom_insufficient"], false);
        assert_eq!(budget["pre_send_decision"], "allowed");
        assert!(!events
            .iter()
            .any(|event| event.kind == "turn_local_compaction_applied"));
        assert!(!events.iter().any(|event| matches!(
            event.kind.as_str(),
            "terminal_missing_brief_settlement"
                | "turn_terminal_brief_settlement_failed"
                | "max_output_tokens_recovery_exhausted"
                | "runtime_error"
        )));

        let transcript = runtime.storage().read_recent_transcript(50).unwrap();
        assert!(transcript.iter().any(|entry| {
            entry.kind == crate::types::TranscriptEntryKind::AssistantRound
                && entry.stop_reason.as_deref() == Some("length")
                && entry.input_tokens == Some(60855)
                && entry.output_tokens == Some(4681)
        }));

        let turns = runtime.storage().read_recent_turns(8).unwrap();
        assert_eq!(turns.len(), 1);
        assert_eq!(
            turns[0].terminal.as_ref().unwrap().kind,
            TurnTerminalKind::Completed
        );
        let briefs: Vec<_> = runtime
            .storage()
            .read_recent_briefs(10)
            .unwrap()
            .into_iter()
            .filter(|brief| brief.turn_id.as_deref() == Some(turns[0].turn_id.as_str()))
            .collect();
        assert_eq!(briefs.len(), 1, "recovery must deliver exactly one brief");
        assert_eq!(briefs[0].text, "Final deliverable report after recovery");

        let settlements: Vec<_> = events
            .iter()
            .filter(|event| {
                event.kind == "queue_entry_settled" && event.data["message_id"] == input.id
            })
            .collect();
        assert_eq!(settlements.len(), 1);
        assert_eq!(settlements[0].data["status"], "processed");
    });
}

#[test]
fn multi_round_tool_then_consecutive_empty_length_exhausts_with_truncation_reason() {
    spawn_runtime("multi-round-tool-consecutive-empty-length", || async {
        let server = ScriptedChatServer::start(vec![
            list_work_items_tool_call_response(Some("Checking work items first."), "tool_calls"),
            issue_5833_empty_length_response(),
            issue_5833_empty_length_response(),
            issue_5833_empty_length_response(),
        ])
        .await;
        let home = tempfile::tempdir().unwrap();
        let runtime = live_turn_runtime(home.path(), &server.url);
        let (_input, scheduled) = claim_operator_turn(&runtime).await;

        run_claimed_turn(&runtime, scheduled).await;

        let observed = server.observed.lock().unwrap();
        assert_eq!(
            observed.len(),
            4,
            "1 tool round + 1 empty length + 2 bounded continuations: {observed:?}"
        );
        let events = runtime.storage().read_recent_events(300).unwrap();
        assert_eq!(
            events
                .iter()
                .filter(|event| event.kind == "tool_executed")
                .count(),
            1,
            "completed tool must not be rerun across exhausted retries"
        );
        assert_eq!(
            events
                .iter()
                .filter(|event| event.kind == "max_output_tokens_recovery")
                .count(),
            2
        );
        let exhaustion: Vec<_> = events
            .iter()
            .filter(|event| event.kind == "max_output_tokens_recovery_exhausted")
            .collect();
        assert_eq!(exhaustion.len(), 1);
        assert_eq!(exhaustion[0].data["attempts"], 2);
        assert_eq!(exhaustion[0].data["stop_reason"], "length");
        assert_eq!(exhaustion[0].data["input_tokens"], 60855);
        assert_eq!(exhaustion[0].data["output_tokens"], 4681);
        assert!(!events.iter().any(|event| matches!(
            event.kind.as_str(),
            "terminal_missing_brief_settlement"
                | "turn_terminal_brief_settlement_failed"
                | "runtime_error"
        )));

        let turns = runtime.storage().read_recent_turns(8).unwrap();
        assert_eq!(turns.len(), 1);
        assert_eq!(
            turns[0].terminal.as_ref().unwrap().kind,
            TurnTerminalKind::Aborted
        );
        let briefs: Vec<_> = runtime
            .storage()
            .read_recent_briefs(10)
            .unwrap()
            .into_iter()
            .filter(|brief| brief.turn_id.as_deref() == Some(turns[0].turn_id.as_str()))
            .collect();
        assert_eq!(briefs.len(), 1);
        assert_eq!(briefs[0].kind, BriefKind::Failure);
        assert!(briefs[0].text.contains("truncated (length)"));
        assert!(briefs[0].text.contains("output recovery was exhausted"));
        assert!(
            !briefs[0].text.contains("Checking work items first."),
            "pre-tool narration must not be delivered as a completed report"
        );
    });
}

#[test]
fn reasoning_only_length_truncation_is_not_treated_as_report() {
    spawn_runtime("reasoning-only-length-truncation", || async {
        // Case A: reasoning_content with empty content recovers to visible text.
        {
            let secret_reasoning = "Private reasoning trace that must never become the brief";
            let server = ScriptedChatServer::start(vec![
                serde_json::json!({
                    "id": "chatcmpl-reasoning-1",
                    "object": "chat.completion",
                    "created": 1,
                    "model": "test",
                    "choices": [{
                        "index": 0,
                        "finish_reason": "length",
                        "message": {
                            "role": "assistant",
                            "content": "",
                            "reasoning_content": secret_reasoning
                        }
                    }],
                    "usage": {
                        "prompt_tokens": 60855,
                        "completion_tokens": 4681,
                        "total_tokens": 65536
                    }
                }),
                text_chat_response("Visible final answer", "stop"),
            ])
            .await;
            let home = tempfile::tempdir().unwrap();
            let runtime = live_turn_runtime(home.path(), &server.url);
            let input = MessageEnvelope::new(
                "default",
                MessageKind::InternalFollowup,
                MessageOrigin::System {
                    subsystem: "test_reasoning".into(),
                },
                AuthorityClass::RuntimeInstruction,
                Priority::Normal,
                MessageBody::Text {
                    text: "produce final report".into(),
                },
            )
            .with_admission(
                MessageDeliverySurface::RuntimeSystem,
                AdmissionContext::RuntimeOwned,
            );
            let scheduled = claim_turn(&runtime, input).await;
            run_claimed_turn(&runtime, scheduled).await;

            assert_eq!(server.observed.lock().unwrap().len(), 2);
            let turns = runtime.storage().read_recent_turns(8).unwrap();
            assert_eq!(turns.len(), 1);
            assert_eq!(
                turns[0].terminal.as_ref().unwrap().kind,
                TurnTerminalKind::Completed
            );
            let briefs: Vec<_> = runtime
                .storage()
                .read_recent_briefs(10)
                .unwrap()
                .into_iter()
                .filter(|brief| brief.turn_id.as_deref() == Some(turns[0].turn_id.as_str()))
                .collect();
            assert_eq!(briefs.len(), 1);
            assert_eq!(briefs[0].text, "Visible final answer");
            assert!(!briefs[0].text.contains(secret_reasoning));
            let events = runtime.storage().read_recent_events(200).unwrap();
            assert_eq!(
                events
                    .iter()
                    .filter(|event| event.kind == "max_output_tokens_recovery")
                    .count(),
                1
            );
            assert!(!events.iter().any(|event| matches!(
                event.kind.as_str(),
                "terminal_missing_brief_settlement" | "turn_terminal_brief_settlement_failed"
            )));
        }

        // Case B: consecutive reasoning-only (content: null, reasoning: "...") exhausts cleanly.
        {
            let secret_reasoning = "Repeated reasoning only without visible answer";
            let reasoning_only = serde_json::json!({
                "id": "chatcmpl-reasoning-exhaust",
                "object": "chat.completion",
                "created": 1,
                "model": "test",
                "choices": [{
                    "index": 0,
                    "finish_reason": "length",
                    "message": {
                        "role": "assistant",
                        "content": null,
                        "reasoning": secret_reasoning
                    }
                }],
                "usage": {
                    "prompt_tokens": 60855,
                    "completion_tokens": 4681,
                    "total_tokens": 65536
                }
            });
            let server = ScriptedChatServer::start(vec![reasoning_only]).await;
            let home = tempfile::tempdir().unwrap();
            let runtime = live_turn_runtime(home.path(), &server.url);
            let (_input, scheduled) = claim_operator_turn(&runtime).await;
            run_claimed_turn(&runtime, scheduled).await;

            assert_eq!(server.observed.lock().unwrap().len(), 3);
            let turns = runtime.storage().read_recent_turns(8).unwrap();
            assert_eq!(turns.len(), 1);
            assert_eq!(
                turns[0].terminal.as_ref().unwrap().kind,
                TurnTerminalKind::Aborted
            );
            let briefs: Vec<_> = runtime
                .storage()
                .read_recent_briefs(10)
                .unwrap()
                .into_iter()
                .filter(|brief| brief.turn_id.as_deref() == Some(turns[0].turn_id.as_str()))
                .collect();
            assert_eq!(briefs.len(), 1);
            assert_eq!(briefs[0].kind, BriefKind::Failure);
            assert!(briefs[0].text.contains("truncated (length)"));
            assert!(!briefs[0].text.contains(secret_reasoning));
            let events = runtime.storage().read_recent_events(200).unwrap();
            assert_eq!(
                events
                    .iter()
                    .filter(|event| event.kind == "max_output_tokens_recovery_exhausted")
                    .count(),
                1
            );
            assert!(!events.iter().any(|event| matches!(
                event.kind.as_str(),
                "terminal_missing_brief_settlement" | "turn_terminal_brief_settlement_failed"
            )));
        }
    });
}

#[test]
fn normal_text_length_with_visible_text_and_valid_tool_calls_are_not_empty_truncations() {
    spawn_runtime("length-control-cases", || async {
        // Control A: ordinary finish_reason=stop with visible text.
        {
            let server =
                ScriptedChatServer::start(vec![text_chat_response("Ordinary report", "stop")])
                    .await;
            let home = tempfile::tempdir().unwrap();
            let runtime = live_turn_runtime(home.path(), &server.url);
            let (_input, scheduled) = claim_operator_turn(&runtime).await;
            run_claimed_turn(&runtime, scheduled).await;

            assert_eq!(server.observed.lock().unwrap().len(), 1);
            let events = runtime.storage().read_recent_events(200).unwrap();
            assert!(!events
                .iter()
                .any(|event| event.kind == "max_output_tokens_recovery"));
            let turns = runtime.storage().read_recent_turns(8).unwrap();
            assert_eq!(
                turns[0].terminal.as_ref().unwrap().kind,
                TurnTerminalKind::Completed
            );
            let briefs = runtime.storage().read_recent_briefs(10).unwrap();
            assert_eq!(briefs[0].text, "Ordinary report");
        }

        // Control B: finish_reason=length WITH visible text keeps normal length handling.
        {
            let server = ScriptedChatServer::start(vec![text_chat_response(
                "Visible text at length boundary",
                "length",
            )])
            .await;
            let home = tempfile::tempdir().unwrap();
            let runtime = live_turn_runtime(home.path(), &server.url);
            let (_input, scheduled) = claim_operator_turn(&runtime).await;
            run_claimed_turn(&runtime, scheduled).await;

            assert_eq!(server.observed.lock().unwrap().len(), 1);
            let events = runtime.storage().read_recent_events(200).unwrap();
            assert!(!events
                .iter()
                .any(|event| event.kind == "max_output_tokens_recovery"));
            let turns = runtime.storage().read_recent_turns(8).unwrap();
            assert_eq!(
                turns[0].terminal.as_ref().unwrap().kind,
                TurnTerminalKind::Completed
            );
            let briefs = runtime.storage().read_recent_briefs(10).unwrap();
            assert_eq!(briefs[0].text, "Visible text at length boundary");
        }

        // Control C: finish_reason=length WITH valid tool call executes the tool normally.
        {
            let server = ScriptedChatServer::start(vec![
                list_work_items_tool_call_response(Some(""), "length"),
                text_chat_response("Report after valid length tool call", "stop"),
            ])
            .await;
            let home = tempfile::tempdir().unwrap();
            let runtime = live_turn_runtime(home.path(), &server.url);
            let (_input, scheduled) = claim_operator_turn(&runtime).await;
            run_claimed_turn(&runtime, scheduled).await;

            assert_eq!(server.observed.lock().unwrap().len(), 2);
            let events = runtime.storage().read_recent_events(200).unwrap();
            assert!(!events
                .iter()
                .any(|event| event.kind == "max_output_tokens_recovery"));
            assert_eq!(
                events
                    .iter()
                    .filter(|event| event.kind == "tool_executed")
                    .count(),
                1
            );
            let turns = runtime.storage().read_recent_turns(8).unwrap();
            assert_eq!(
                turns[0].terminal.as_ref().unwrap().kind,
                TurnTerminalKind::Completed
            );
            let briefs = runtime.storage().read_recent_briefs(10).unwrap();
            assert_eq!(briefs[0].text, "Report after valid length tool call");
        }
    });
}
