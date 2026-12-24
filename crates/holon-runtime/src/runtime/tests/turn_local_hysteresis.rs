//! End-to-end runtime tests for #5564:
//! - Dual-watermark hysteresis (`prompt_budget_exceeded` & `tool_output_budget_exceeded`)
//!   across 30+ round turns with byte-frozen `frozen_recap` and `compaction_epoch`-aligned
//!   `InputBudgetSample` calibration recovery.
//! - OpenAI `/responses/compact` watermark separation (80% remote / 92% local hard floor),
//!   strict append-only mutual exclusion, and process-wide per-route 404/501 negative caching.

use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc, Mutex as StdMutex,
};

use anyhow::Result;
use async_trait::async_trait;
use axum::{http::StatusCode, routing::post, Json, Router};
use holon_context::turn_local_projection::{
    estimate_tool_specs_tokens, CONTINUATION_BUDGET_SAFETY_MARGIN_TOKENS,
};
use holon_provider::provider::{
    AttemptTokenUsage, ConversationMessage, ModelBlock, ProviderTurnRequest, ProviderTurnResponse,
};
use serde_json::{json, Value};
use tempfile::tempdir;
use tokio::net::TcpListener;
use tokio::sync::Mutex;

use crate::config::{
    CredentialKind, CredentialSource, ProviderAuthConfig, ProviderEndpointId, ProviderId,
    ProviderRuntimeConfig, ProviderTransportKind,
};
use crate::context::ContextConfig;
use crate::provider::{AgentProvider, OpenAiProvider};
use crate::runtime::{LoopControlOptions, RuntimeHandle};
use crate::types::{AgentProfilePreset, AuthorityClass, TurnTerminalKind};

use super::support::{context_config, test_effective_prompt};

fn find_recap_text(conversation: &[ConversationMessage]) -> Option<String> {
    conversation.iter().find_map(|msg| match msg {
        ConversationMessage::UserText(text)
            if text.starts_with("Turn-local recap for older completed rounds") =>
        {
            Some(text.clone())
        }
        _ => None,
    })
}

fn public_tools_overhead(workspace: &std::path::Path) -> usize {
    let tools = crate::tool::dispatch::filter_model_tool_specs_for_policy(
        crate::tool::ToolRegistry::new(workspace.to_path_buf())
            .tool_specs_with_families()
            .unwrap(),
        |family| AgentProfilePreset::PublicNamed.allows_tool_capability_family(family),
    )
    .into_iter()
    .filter(|tool| tool.name != crate::tool::names::X_SEARCH)
    .collect::<Vec<_>>();
    estimate_tool_specs_tokens(&tools)
}

async fn spawn_mock_server(router: Router) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    format!("http://{addr}")
}

fn openai_runtime_config(base_url: String) -> ProviderRuntimeConfig {
    ProviderRuntimeConfig {
        id: ProviderId::openai(),
        route_provider: ProviderId::openai(),
        route_endpoint: ProviderEndpointId::default_endpoint(),
        transport: ProviderTransportKind::OpenAiResponses,
        base_url,
        auth: ProviderAuthConfig {
            source: CredentialSource::Env,
            kind: CredentialKind::ApiKey,
            ..Default::default()
        },
        headers: Default::default(),
        timeouts: Default::default(),
        credential: Some("test-openai-key".into()),
        credential_store_path: None,
        codex_home: None,
        originator: None,
        reasoning_effort: None,
        context_management: Default::default(),
        builtin_web_search: None,
    }
}

struct HysteresisLoopProvider {
    total_tool_rounds: usize,
    assistant_repeat: usize,
    stdout_bytes: usize,
    calls: Mutex<usize>,
    requests: Mutex<Vec<ProviderTurnRequest>>,
}

#[async_trait]
impl AgentProvider for HysteresisLoopProvider {
    fn transport_id(&self) -> Option<&'static str> {
        Some("anthropic_messages")
    }

    async fn complete_turn(&self, request: ProviderTurnRequest) -> Result<ProviderTurnResponse> {
        let est = holon_context::turn_local_projection::ProjectionInputEstimate::new(
            &request.prompt_frame,
            &request.conversation,
            &request.tools,
        );
        self.requests.lock().await.push(request);
        let mut calls = self.calls.lock().await;
        *calls += 1;
        let round = *calls;
        let actual_input = (est.original_tokens as u64)
            .saturating_add(1_200)
            .max(1_200);
        let normalized = AttemptTokenUsage::from_inclusive_input(actual_input, 0, 0, 64, None);

        if round > self.total_tool_rounds {
            return Ok(ProviderTurnResponse {
                blocks: vec![ModelBlock::Text {
                    text: format!("Completed after {round} rounds."),
                }],
                stop_reason: Some("end_turn".into()),
                input_tokens: actual_input,
                output_tokens: 64,
                cache_usage: None,
                normalized_token_usage: Some(normalized),
                provider_message_id: Some(format!("msg-{round}")),
                provider_request_id: Some(format!("req-{round}")),
                request_diagnostics: None,
            });
        }

        let text = format!(
            "Round {round} progress. {}",
            "step_detail_text ".repeat(self.assistant_repeat)
        );
        let cmd = if self.stdout_bytes > 0 {
            format!("head -c {} /dev/zero | tr '\\0' 'x'", self.stdout_bytes)
        } else {
            format!("printf 'ok-round-{round}'")
        };

        Ok(ProviderTurnResponse {
            blocks: vec![
                ModelBlock::Text { text },
                ModelBlock::ToolUse {
                    id: format!("exec-r{round}"),
                    name: "ExecCommand".into(),
                    input: json!({
                        "cmd": cmd,
                        "yield_time_ms": 30000
                    }),
                    kind: crate::provider::ModelToolCallKind::Function,
                    provider_data: None,
                },
            ],
            stop_reason: Some("tool_use".into()),
            input_tokens: actual_input,
            output_tokens: 64,
            cache_usage: None,
            normalized_token_usage: Some(normalized),
            provider_message_id: Some(format!("msg-{round}")),
            provider_request_id: Some(format!("req-{round}")),
            request_diagnostics: None,
        })
    }
}

#[tokio::test]
async fn thirty_plus_round_prompt_budget_hysteresis_recovers_calibration_and_freezes_recap() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let tool_overhead = public_tools_overhead(workspace.path());
    // Effective continuation window = 12,000 tokens; trigger at 85% of total prompt budget.
    let prompt_budget_estimated_tokens =
        tool_overhead + CONTINUATION_BUDGET_SAFETY_MARGIN_TOKENS + 12_000;
    let compaction_trigger_estimated_tokens = prompt_budget_estimated_tokens * 85 / 100;

    let provider = Arc::new(HysteresisLoopProvider {
        total_tool_rounds: 35,
        assistant_repeat: 70, // ~300 tokens/round of assistant text + ~80 tokens tool I/O
        stdout_bytes: 0,
        calls: Mutex::new(0),
        requests: Mutex::new(Vec::new()),
    });
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        provider.clone(),
        "default".into(),
        ContextConfig {
            prompt_budget_estimated_tokens,
            compaction_trigger_estimated_tokens,
            compaction_keep_recent_estimated_tokens: 3_000,
            turn_projection_budget_ratio: 1.0,
            turn_projection_min_budget: 0,
            turn_projection_max_budget: prompt_budget_estimated_tokens,
            callback_base_url: String::new(),
            ..context_config()
        },
    )
    .unwrap();

    let before_seq = runtime.storage().latest_event_seq().unwrap().unwrap_or(0);
    let outcome = runtime
        .run_agent_loop(
            "default",
            AuthorityClass::OperatorInstruction,
            test_effective_prompt(),
            LoopControlOptions {
                max_tool_rounds: Some(40),
            },
        )
        .await
        .unwrap();
    assert_eq!(outcome.terminal_kind, TurnTerminalKind::Completed);
    assert_eq!(outcome.final_text, "Completed after 36 rounds.");
    assert_eq!(*provider.calls.lock().await, 36);

    let events = runtime
        .storage()
        .read_event_page_matching(
            None,
            Some(before_seq),
            usize::MAX,
            crate::storage::EventLogPageOrder::Asc,
            |_| true,
        )
        .unwrap()
        .events;

    // Zero synchronous RuntimeCheckpoint rounds.
    assert!(!events.iter().any(|event| {
        event.kind == "turn_local_checkpoint_requested"
            || event.kind == "turn_local_checkpoint_recorded"
            || event.kind == "turn_local_checkpoint_resume_requested"
            || (event.kind == "assistant_round_recorded"
                && event.data["round_purpose"] == "runtime_checkpoint")
    }));

    let cut_rounds: Vec<usize> = events
        .iter()
        .filter(|event| {
            event.kind == "turn_local_compaction_applied" && event.data["cut_advanced"] == true
        })
        .map(|event| event.data["round"].as_u64().unwrap() as usize)
        .collect();
    assert!(
        !cut_rounds.is_empty(),
        "35-round turn must cross 85% trigger at least once"
    );
    for pair in cut_rounds.windows(2) {
        assert!(
            pair[1] - pair[0] >= 10,
            "hysteresis must prevent consecutive re-compactions: {cut_rounds:?}"
        );
    }

    // Check frozen_recap byte constancy across 10+ consecutive rounds after first cut.
    let first_cut_round = cut_rounds[0];
    let requests = provider.requests.lock().await;
    let epoch1_recap =
        find_recap_text(&requests[first_cut_round - 1].conversation).expect("epoch 1 frozen_recap");
    let end_of_epoch1 = cut_rounds
        .get(1)
        .copied()
        .unwrap_or(requests.len() + 1)
        .saturating_sub(1);
    let frozen_span = end_of_epoch1.saturating_sub(first_cut_round);
    assert!(
        frozen_span >= 10,
        "expected >= 10 consecutive byte-frozen rounds after cut at round {first_cut_round}, got {frozen_span} (cuts={cut_rounds:?})"
    );
    for round_num in (first_cut_round + 1)..=end_of_epoch1 {
        assert_eq!(
            find_recap_text(&requests[round_num - 1].conversation).as_deref(),
            Some(epoch1_recap.as_str()),
            "round {round_num} frozen_recap bytes must remain 100% identical within epoch 1"
        );
    }

    // Verify `calibration_source` recovers to "previous_actual_input" on the VERY NEXT round
    // after `cut_round` advances AND incorporates the +1,200 tokenizer drift!
    let next_round_after_cut = first_cut_round + 1;
    let next_round_finished = events
        .iter()
        .find(|event| {
            event.kind == "provider_request_finished"
                && event.data["request_input_budget"]["round"].as_u64()
                    == Some(next_round_after_cut as u64)
        })
        .expect("missing provider_request_finished for round after cut");
    assert_eq!(
        next_round_finished.data["request_input_budget"]["calibration_source"].as_str(),
        Some("previous_actual_input"),
        "round {next_round_after_cut} immediately following cut advance must recover previous_actual_input calibration"
    );
    let calibrated_effective = next_round_finished.data["request_input_budget"]
        ["calibrated_projection_estimated_input_tokens"]
        .as_u64()
        .unwrap_or_default();
    let calibrated_original = next_round_finished.data["request_input_budget"]
        ["projection_estimated_input_tokens"]
        .as_u64()
        .unwrap_or_default();
    assert!(
        calibrated_effective >= calibrated_original.saturating_add(1_000),
        "recovered calibration must reflect +1,200 actual_input drift (calibrated={calibrated_effective}, projected={calibrated_original})"
    );
}

#[tokio::test]
async fn thirty_plus_round_tool_output_hysteresis_recovers_calibration_and_freezes_recap() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let tool_overhead = public_tools_overhead(workspace.path());
    // Large total prompt budget (150k effective) so cumulative active-tail tool output
    // triggers (default 40,000 tokens -> target 22,000) well before total prompt budget!
    let prompt_budget_estimated_tokens =
        tool_overhead + CONTINUATION_BUDGET_SAFETY_MARGIN_TOKENS + 150_000;
    let compaction_trigger_estimated_tokens = prompt_budget_estimated_tokens * 85 / 100;

    // Each round produces ~6,000 bytes (~1,500 tokens) of stdout (below 2,500 per-tool cap,
    // so ~26 rounds accumulate ~40,000 tokens of active-tail tool output -> cut drops to
    // <= 22,000 -> 11+ consecutive frozen rounds!).
    let provider = Arc::new(HysteresisLoopProvider {
        total_tool_rounds: 40,
        assistant_repeat: 4,
        stdout_bytes: 6_000,
        calls: Mutex::new(0),
        requests: Mutex::new(Vec::new()),
    });
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        provider.clone(),
        "default".into(),
        ContextConfig {
            prompt_budget_estimated_tokens,
            compaction_trigger_estimated_tokens,
            compaction_keep_recent_estimated_tokens: 30_000,
            turn_projection_budget_ratio: 1.0,
            turn_projection_min_budget: 0,
            turn_projection_max_budget: prompt_budget_estimated_tokens,
            callback_base_url: String::new(),
            ..context_config()
        },
    )
    .unwrap();

    let before_seq = runtime.storage().latest_event_seq().unwrap().unwrap_or(0);
    let outcome = runtime
        .run_agent_loop(
            "default",
            AuthorityClass::OperatorInstruction,
            test_effective_prompt(),
            LoopControlOptions {
                max_tool_rounds: Some(45),
            },
        )
        .await
        .unwrap();
    assert_eq!(outcome.terminal_kind, TurnTerminalKind::Completed);
    assert_eq!(*provider.calls.lock().await, 41);

    let events = runtime
        .storage()
        .read_event_page_matching(
            None,
            Some(before_seq),
            usize::MAX,
            crate::storage::EventLogPageOrder::Asc,
            |_| true,
        )
        .unwrap()
        .events;

    let tool_cut_events: Vec<_> = events
        .iter()
        .filter(|event| {
            event.kind == "turn_local_compaction_applied"
                && event.data["cut_advanced"] == true
                && event.data["trigger_reason"] == "tool_output_budget_exceeded"
        })
        .collect();
    assert!(
        !tool_cut_events.is_empty(),
        "high-frequency tool output turn must trigger tool_output_budget_exceeded cut advance"
    );
    let first_cut_round = tool_cut_events[0].data["round"].as_u64().unwrap() as usize;
    let requests = provider.requests.lock().await;
    let epoch1_recap = find_recap_text(&requests[first_cut_round - 1].conversation)
        .expect("epoch 1 tool-output frozen_recap");

    let next_cut_round = events
        .iter()
        .filter(|event| {
            event.kind == "turn_local_compaction_applied" && event.data["cut_advanced"] == true
        })
        .map(|event| event.data["round"].as_u64().unwrap() as usize)
        .find(|&r| r > first_cut_round)
        .unwrap_or(requests.len() + 1);
    let frozen_span = next_cut_round
        .saturating_sub(1)
        .saturating_sub(first_cut_round);
    assert!(
        frozen_span >= 10,
        "expected >= 10 consecutive byte-frozen rounds after tool-output cut at round {first_cut_round}, got {frozen_span}"
    );
    for round_num in (first_cut_round + 1)..next_cut_round {
        assert_eq!(
            find_recap_text(&requests[round_num - 1].conversation).as_deref(),
            Some(epoch1_recap.as_str()),
            "round {round_num} frozen_recap must remain 100% byte-identical"
        );
    }

    let next_round_finished = events
        .iter()
        .find(|event| {
            event.kind == "provider_request_finished"
                && event.data["request_input_budget"]["round"].as_u64()
                    == Some((first_cut_round + 1) as u64)
        })
        .expect("missing provider_request_finished after tool-output cut");
    assert_eq!(
        next_round_finished.data["request_input_budget"]["calibration_source"].as_str(),
        Some("previous_actual_input")
    );
}

#[tokio::test]
async fn openai_responses_remote_compaction_avoids_local_rewrite_and_strict_append_only_loss() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let tool_overhead = public_tools_overhead(workspace.path());
    let prompt_budget_estimated_tokens =
        tool_overhead + CONTINUATION_BUDGET_SAFETY_MARGIN_TOKENS + 10_000;
    let remote_trigger = holon_domain::default_openai_remote_compaction_trigger_estimated_tokens(
        prompt_budget_estimated_tokens,
    ) as u64;

    let response_bodies = Arc::new(StdMutex::new(Vec::<Value>::new()));
    let response_bodies_srv = response_bodies.clone();
    let compact_hits = Arc::new(AtomicUsize::new(0));
    let compact_hits_srv = compact_hits.clone();
    let attempts = Arc::new(AtomicUsize::new(0));
    let attempts_srv = attempts.clone();

    let base_url = spawn_mock_server(
        Router::new()
            .route(
                "/responses",
                post(move |Json(body): Json<Value>| {
                    let captured = response_bodies_srv.clone();
                    let attempts = attempts_srv.clone();
                    async move {
                        captured.lock().unwrap().push(body);
                        let step = attempts.fetch_add(1, Ordering::SeqCst);
                        match step {
                            // Round 1: well under 80%, establishes OpenAiProviderWindow without
                            // tripping pre-send compaction before Round 2.
                            0 => Json(json!({
                                "id": "resp_1",
                                "status": "completed",
                                "usage": { "input_tokens": remote_trigger / 2, "output_tokens": 50 },
                                "output": [
                                    {
                                        "type": "message",
                                        "role": "assistant",
                                        "content": [{ "type": "output_text", "text": "step 1" }]
                                    },
                                    {
                                        "type": "function_call",
                                        "call_id": "call_r1",
                                        "name": "ExecCommand",
                                        "arguments": serde_json::to_string(&json!({
                                            "cmd": "echo round1-ok",
                                            "yield_time_ms": 30000
                                        })).unwrap()
                                    }
                                ]
                            })),
                            // Round 2: reports input_tokens >= 80% -> triggers post-response /responses/compact!
                            1 => Json(json!({
                                "id": "resp_2",
                                "status": "completed",
                                "usage": { "input_tokens": remote_trigger + 500, "output_tokens": 50 },
                                "output": [
                                    {
                                        "type": "message",
                                        "role": "assistant",
                                        "content": [{ "type": "output_text", "text": "step 2" }]
                                    },
                                    {
                                        "type": "function_call",
                                        "call_id": "call_r2",
                                        "name": "ExecCommand",
                                        "arguments": serde_json::to_string(&json!({
                                            "cmd": "head -c 9000 /dev/zero | tr '\\0' 'b'",
                                            "yield_time_ms": 30000
                                        })).unwrap()
                                    }
                                ]
                            })),
                            // Round 3: replays remotely compacted window; reports small post-compact input_tokens!
                            2 => Json(json!({
                                "id": "resp_3",
                                "status": "completed",
                                "usage": { "input_tokens": remote_trigger / 3, "output_tokens": 50 },
                                "output": [
                                    {
                                        "type": "message",
                                        "role": "assistant",
                                        "content": [{ "type": "output_text", "text": "step 3" }]
                                    },
                                    {
                                        "type": "function_call",
                                        "call_id": "call_r3",
                                        "name": "ExecCommand",
                                        "arguments": serde_json::to_string(&json!({
                                            "cmd": "head -c 9000 /dev/zero | tr '\\0' 'c'",
                                            "yield_time_ms": 30000
                                        })).unwrap()
                                    }
                                ]
                            })),
                            // Round 4: pushes uncompacted local completed_rounds past 85% trigger
                            // while remote window remains << 92%.
                            3 => Json(json!({
                                "id": "resp_4",
                                "status": "completed",
                                "usage": { "input_tokens": remote_trigger / 3, "output_tokens": 50 },
                                "output": [
                                    {
                                        "type": "message",
                                        "role": "assistant",
                                        "content": [{ "type": "output_text", "text": "step 4" }]
                                    },
                                    {
                                        "type": "function_call",
                                        "call_id": "call_r4",
                                        "name": "ExecCommand",
                                        "arguments": serde_json::to_string(&json!({
                                            "cmd": "head -c 9000 /dev/zero | tr '\\0' 'd'",
                                            "yield_time_ms": 30000
                                        })).unwrap()
                                    }
                                ]
                            })),
                            // Round 5: even though local uncompacted completed_rounds exceed 85%,
                            // remote window is still << 92%, so local must NOT rewrite conversation!
                            _ => Json(json!({
                                "id": "resp_5",
                                "status": "completed",
                                "usage": { "input_tokens": remote_trigger / 2, "output_tokens": 50 },
                                "output": [
                                    {
                                        "type": "message",
                                        "role": "assistant",
                                        "content": [{ "type": "output_text", "text": "All done with remote compaction." }]
                                    }
                                ]
                            })),
                        }
                    }
                }),
            )
            .route(
                "/responses/compact",
                post(move || {
                    let compact_hits = compact_hits_srv.clone();
                    async move {
                        compact_hits.fetch_add(1, Ordering::SeqCst);
                        Json(json!({
                            "output": [
                                { "type": "compaction", "encrypted_content": "opaque_compacted_state" }
                            ]
                        }))
                    }
                }),
            ),
    )
    .await;

    let provider_cfg = openai_runtime_config(base_url);
    let provider: Arc<dyn AgentProvider> = Arc::new(
        OpenAiProvider::from_runtime_config_with_compaction_policy_and_context_window(
            &provider_cfg,
            "gpt-5.4",
            4_096,
            Some(prompt_budget_estimated_tokens + 32_000),
            dir.path(),
            holon_provider::provider::transports::OpenAiCompactionPolicy {
                trigger_input_tokens: remote_trigger,
            },
        )
        .unwrap(),
    );
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        provider,
        "default".into(),
        ContextConfig {
            prompt_budget_estimated_tokens,
            compaction_trigger_estimated_tokens: prompt_budget_estimated_tokens * 85 / 100,
            compaction_keep_recent_estimated_tokens: 2_000,
            turn_projection_budget_ratio: 1.0,
            turn_projection_min_budget: 0,
            turn_projection_max_budget: prompt_budget_estimated_tokens,
            callback_base_url: String::new(),
            ..context_config()
        },
    )
    .unwrap();

    let before_seq = runtime.storage().latest_event_seq().unwrap().unwrap_or(0);
    let outcome = runtime
        .run_agent_loop(
            "default",
            AuthorityClass::OperatorInstruction,
            test_effective_prompt(),
            LoopControlOptions {
                max_tool_rounds: Some(10),
            },
        )
        .await
        .unwrap();
    assert_eq!(outcome.terminal_kind, TurnTerminalKind::Completed);
    assert_eq!(compact_hits.load(Ordering::SeqCst), 1);

    let events = runtime
        .storage()
        .read_event_page_matching(
            None,
            Some(before_seq),
            usize::MAX,
            crate::storage::EventLogPageOrder::Asc,
            |_| true,
        )
        .unwrap()
        .events;

    // Local compaction must NOT rewrite conversation while remote window stays < 92%.
    assert!(
        !events
            .iter()
            .any(|event| event.kind == "turn_local_compaction_applied"),
        "local ActiveCompactionCut must not rewrite conversation while remote window < 92%"
    );

    // Every continuation round must preserve strict append-only (no conversation_not_strict_append_only).
    for event in events
        .iter()
        .filter(|e| e.kind == "provider_round_completed")
    {
        let fallback_reason = event.data["provider_request_diagnostics"]
            ["incremental_continuation"]["fallback_reason"]
            .as_str();
        assert_ne!(
            fallback_reason,
            Some("conversation_not_strict_append_only"),
            "remote compaction must not degrade into conversation_not_strict_append_only: {:?}",
            event.data["provider_request_diagnostics"]
        );
    }

    // Round 3 must replay the compacted provider window and Round 4 must hit incremental_continuation.
    let round3 = events
        .iter()
        .find(|e| e.kind == "provider_round_completed" && e.data["round"] == 3)
        .expect("round 3 event");
    assert_eq!(
        round3.data["provider_request_diagnostics"]["request_lowering_mode"].as_str(),
        Some("provider_window_compacted"),
        "round 3 diagnostics: {:?}",
        round3.data["provider_request_diagnostics"]
    );
    let round4 = events
        .iter()
        .find(|e| e.kind == "provider_round_completed" && e.data["round"] == 4)
        .expect("round 4 event");
    assert_eq!(
        round4.data["provider_request_diagnostics"]["request_lowering_mode"].as_str(),
        Some("incremental_continuation"),
        "round 4 diagnostics: {:?}",
        round4.data["provider_request_diagnostics"]
    );
}

#[tokio::test]
async fn openai_responses_compact_404_and_501_negative_cache_falls_back_to_local_active_cut() {
    for status in [StatusCode::NOT_FOUND, StatusCode::NOT_IMPLEMENTED] {
        let dir = tempdir().unwrap();
        let workspace = tempdir().unwrap();
        let tool_overhead = public_tools_overhead(workspace.path());
        let prompt_budget_estimated_tokens =
            tool_overhead + CONTINUATION_BUDGET_SAFETY_MARGIN_TOKENS + 3_500;
        let remote_trigger = holon_domain::default_openai_remote_compaction_trigger_estimated_tokens(
            prompt_budget_estimated_tokens,
        ) as u64;

        let compact_hits = Arc::new(AtomicUsize::new(0));
        let compact_hits_srv = compact_hits.clone();
        let attempts = Arc::new(AtomicUsize::new(0));
        let attempts_srv = attempts.clone();

        let base_url = spawn_mock_server(
            Router::new()
                .route(
                    "/responses",
                    post(move || {
                        let attempts = attempts_srv.clone();
                        async move {
                            let step = attempts.fetch_add(1, Ordering::SeqCst);
                            match step {
                                // Turn 1, Round 1: >= 80% triggers /responses/compact -> 404/501!
                                0 => Json(json!({
                                    "id": "resp_t1_r1",
                                    "status": "completed",
                                    "usage": { "input_tokens": remote_trigger + 400, "output_tokens": 50 },
                                    "output": [
                                        {
                                            "type": "message",
                                            "role": "assistant",
                                            "content": [{ "type": "output_text", "text": "t1 r1 ".repeat(150) }]
                                        },
                                        {
                                            "type": "function_call",
                                            "call_id": "call_t1_r1",
                                            "name": "ExecCommand",
                                            "arguments": serde_json::to_string(&json!({
                                                "cmd": "head -c 5000 /dev/zero | tr '\\0' 'x'",
                                                "yield_time_ms": 30000
                                            })).unwrap()
                                        }
                                    ]
                                })),
                                // Turn 1, Round 2: pushes over 85% locally -> falls back to local ActiveCompactionCut.
                                1 => Json(json!({
                                    "id": "resp_t1_r2",
                                    "status": "completed",
                                    "usage": { "input_tokens": remote_trigger + 1_200, "output_tokens": 50 },
                                    "output": [
                                        {
                                            "type": "message",
                                            "role": "assistant",
                                            "content": [{ "type": "output_text", "text": "t1 r2 ".repeat(150) }]
                                        },
                                        {
                                            "type": "function_call",
                                            "call_id": "call_t1_r2",
                                            "name": "ExecCommand",
                                            "arguments": serde_json::to_string(&json!({
                                                "cmd": "head -c 5000 /dev/zero | tr '\\0' 'y'",
                                                "yield_time_ms": 30000
                                            })).unwrap()
                                        }
                                    ]
                                })),
                                // Turn 1, Round 3: finishes Turn 1 after local ActiveCompactionCut.
                                2 => Json(json!({
                                    "id": "resp_t1_r3",
                                    "status": "completed",
                                    "usage": { "input_tokens": remote_trigger / 2, "output_tokens": 50 },
                                    "output": [
                                        {
                                            "type": "message",
                                            "role": "assistant",
                                            "content": [{ "type": "output_text", "text": "Turn 1 complete after local compaction." }]
                                        }
                                    ]
                                })),
                                // Turn 2, Round 1 (fresh OpenAiProvider instance): high usage must NOT re-call /compact!
                                _ => Json(json!({
                                    "id": "resp_t2_r1",
                                    "status": "completed",
                                    "usage": { "input_tokens": remote_trigger + 500, "output_tokens": 50 },
                                    "output": [
                                        {
                                            "type": "message",
                                            "role": "assistant",
                                            "content": [{ "type": "output_text", "text": "Turn 2 skipped /compact via negative cache." }]
                                        }
                                    ]
                                })),
                            }
                        }
                    }),
                )
                .route(
                    "/responses/compact",
                    post(move || {
                        let compact_hits = compact_hits_srv.clone();
                        async move {
                            compact_hits.fetch_add(1, Ordering::SeqCst);
                            (
                                status,
                                Json(json!({
                                    "error": { "message": "not supported", "type": "invalid_request_error" }
                                })),
                            )
                        }
                    }),
                ),
        )
        .await;

        let provider_cfg = openai_runtime_config(base_url);
        let build_provider = || -> Arc<dyn AgentProvider> {
            Arc::new(
                OpenAiProvider::from_runtime_config_with_compaction_policy_and_context_window(
                    &provider_cfg,
                    "gpt-5.4",
                    4_096,
                    Some(prompt_budget_estimated_tokens),
                    dir.path(),
                    holon_provider::provider::transports::OpenAiCompactionPolicy {
                        trigger_input_tokens: remote_trigger,
                    },
                )
                .unwrap(),
            )
        };

        let ctx_cfg = ContextConfig {
            prompt_budget_estimated_tokens,
            compaction_trigger_estimated_tokens: prompt_budget_estimated_tokens * 85 / 100,
            compaction_keep_recent_estimated_tokens: 1_000,
            turn_projection_budget_ratio: 1.0,
            turn_projection_min_budget: 0,
            turn_projection_max_budget: prompt_budget_estimated_tokens,
            callback_base_url: String::new(),
            ..context_config()
        };

        let runtime_t1 = RuntimeHandle::new(
            "default",
            dir.path().to_path_buf(),
            workspace.path().to_path_buf(),
            "http://127.0.0.1:7878".into(),
            build_provider(),
            "default".into(),
            ctx_cfg.clone(),
        )
        .unwrap();
        let before_seq = runtime_t1
            .storage()
            .latest_event_seq()
            .unwrap()
            .unwrap_or(0);
        let t1_outcome = runtime_t1
            .run_agent_loop(
                "default",
                AuthorityClass::OperatorInstruction,
                test_effective_prompt(),
                LoopControlOptions {
                    max_tool_rounds: Some(10),
                },
            )
            .await
            .unwrap();
        assert_eq!(t1_outcome.terminal_kind, TurnTerminalKind::Completed);
        assert_eq!(
            compact_hits.load(Ordering::SeqCst),
            1,
            "status={status}: /responses/compact must only be attempted once before negative caching"
        );

        let events = runtime_t1
            .storage()
            .read_event_page_matching(
                None,
                Some(before_seq),
                usize::MAX,
                crate::storage::EventLogPageOrder::Asc,
                |_| true,
            )
            .unwrap()
            .events;
        assert!(
            events.iter().any(|event| {
                event.kind == "turn_local_compaction_applied"
                    && event.data["cut_advanced"] == true
            }),
            "status={status}: runtime must smoothly fall back to local ActiveCompactionCut after 404/501"
        );
        // Round 3 after local cut advance must have explicitly reset OpenAiContinuationState
        // (lowering as full_request with not_applicable_initial_request, NOT mismatch).
        let round3 = events
            .iter()
            .find(|e| e.kind == "provider_round_completed" && e.data["round"] == 3)
            .expect("round 3 event");
        assert_eq!(
            round3.data["provider_request_diagnostics"]["request_lowering_mode"].as_str(),
            Some("full_request")
        );
        assert_eq!(
            round3.data["provider_request_diagnostics"]["incremental_continuation"]
                ["fallback_reason"]
                .as_str(),
            Some("not_applicable_initial_request"),
            "status={status}: advancing local ActiveCompactionCut must explicitly reset OpenAiContinuationState"
        );

        // Turn 2 with a fresh provider instance in the same process must skip /compact immediately!
        let dir2 = tempdir().unwrap();
        let runtime_t2 = RuntimeHandle::new(
            "default",
            dir2.path().to_path_buf(),
            workspace.path().to_path_buf(),
            "http://127.0.0.1:7878".into(),
            build_provider(),
            "default".into(),
            ctx_cfg,
        )
        .unwrap();
        let t2_outcome = runtime_t2
            .run_agent_loop(
                "default",
                AuthorityClass::OperatorInstruction,
                test_effective_prompt(),
                LoopControlOptions {
                    max_tool_rounds: Some(5),
                },
            )
            .await
            .unwrap();
        assert_eq!(t2_outcome.terminal_kind, TurnTerminalKind::Completed);
        assert_eq!(
            compact_hits.load(Ordering::SeqCst),
            1,
            "status={status}: Turn 2 in the same process must reuse negative cache and never re-call /compact"
        );
    }
}

#[tokio::test]
async fn openai_responses_remote_compaction_continues_across_pending_wait_report() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let base_config = super::support::continuation_ready_context_config(&workspace, 24_000);
    let prompt_budget_estimated_tokens = base_config.prompt_budget_estimated_tokens;
    let remote_trigger = holon_domain::default_openai_remote_compaction_trigger_estimated_tokens(
        prompt_budget_estimated_tokens,
    ) as u64;

    let response_bodies = Arc::new(StdMutex::new(Vec::<Value>::new()));
    let response_bodies_srv = response_bodies.clone();
    let compact_hits = Arc::new(AtomicUsize::new(0));
    let compact_hits_srv = compact_hits.clone();
    let attempts = Arc::new(AtomicUsize::new(0));
    let attempts_srv = attempts.clone();

    let base_url = spawn_mock_server(
        Router::new()
            .route(
                "/responses",
                post(move |Json(body): Json<Value>| {
                    let captured = response_bodies_srv.clone();
                    let attempts = attempts_srv.clone();
                    async move {
                        captured.lock().unwrap().push(body);
                        let step = attempts.fetch_add(1, Ordering::SeqCst);
                        match step {
                            // Round 1: establishes OpenAiProviderWindow.
                            0 => Json(json!({
                                "id": "resp_wait_1",
                                "status": "completed",
                                "usage": { "input_tokens": remote_trigger / 2, "output_tokens": 50 },
                                "output": [
                                    {
                                        "type": "message",
                                        "role": "assistant",
                                        "content": [{ "type": "output_text", "text": "step 1" }]
                                    },
                                    {
                                        "type": "function_call",
                                        "call_id": "call_wait_r1",
                                        "name": "ExecCommand",
                                        "arguments": serde_json::to_string(&json!({
                                            "cmd": "echo round1-ok",
                                            "yield_time_ms": 30000
                                        })).unwrap()
                                    }
                                ]
                            })),
                            // Round 2: triggers post-response /responses/compact.
                            1 => Json(json!({
                                "id": "resp_wait_2",
                                "status": "completed",
                                "usage": { "input_tokens": remote_trigger + 500, "output_tokens": 50 },
                                "output": [
                                    {
                                        "type": "message",
                                        "role": "assistant",
                                        "content": [{ "type": "output_text", "text": "step 2" }]
                                    },
                                    {
                                        "type": "function_call",
                                        "call_id": "call_wait_r2",
                                        "name": "ExecCommand",
                                        "arguments": serde_json::to_string(&json!({
                                            "cmd": "head -c 24000 /dev/zero | tr '\\0' 'b'",
                                            "yield_time_ms": 30000
                                        })).unwrap()
                                    }
                                ]
                            })),
                            // Round 3: replays remote compaction window and adds big tool output.
                            2 => Json(json!({
                                "id": "resp_wait_3",
                                "status": "completed",
                                "usage": { "input_tokens": remote_trigger / 3, "output_tokens": 50 },
                                "output": [
                                    {
                                        "type": "message",
                                        "role": "assistant",
                                        "content": [{ "type": "output_text", "text": "step 3" }]
                                    },
                                    {
                                        "type": "function_call",
                                        "call_id": "call_wait_r3",
                                        "name": "ExecCommand",
                                        "arguments": serde_json::to_string(&json!({
                                            "cmd": "head -c 24000 /dev/zero | tr '\\0' 'c'",
                                            "yield_time_ms": 30000
                                        })).unwrap()
                                    }
                                ]
                            })),
                            // Round 4: pushes uncompacted local completed_rounds past the 85%
                            // trigger while remote window remains well below 92%.
                            3 => Json(json!({
                                "id": "resp_wait_4",
                                "status": "completed",
                                "usage": { "input_tokens": remote_trigger / 3, "output_tokens": 50 },
                                "output": [
                                    {
                                        "type": "message",
                                        "role": "assistant",
                                        "content": [{ "type": "output_text", "text": "step 4" }]
                                    },
                                    {
                                        "type": "function_call",
                                        "call_id": "call_wait_r4",
                                        "name": "ExecCommand",
                                        "arguments": serde_json::to_string(&json!({
                                            "cmd": "head -c 24000 /dev/zero | tr '\\0' 'd'",
                                            "yield_time_ms": 30000
                                        })).unwrap()
                                    }
                                ]
                            })),
                            // Round 5: enters awaiting_final_report via WaitFor(delivery=final).
                            4 => Json(json!({
                                "id": "resp_wait_5",
                                "status": "completed",
                                "usage": { "input_tokens": remote_trigger / 3, "output_tokens": 50 },
                                "output": [
                                    {
                                        "type": "function_call",
                                        "call_id": "call_wait_final",
                                        "name": "WaitFor",
                                        "arguments": serde_json::to_string(&json!({
                                            "wake": "external",
                                            "delivery": "final",
                                            "reason": "waiting for checks",
                                            "resource": "github:holon-run/holon#5773"
                                        })).unwrap()
                                    }
                                ]
                            })),
                            // Round 6 (pending-report continuation): must keep identical wire tools
                            // and continue the active remote compaction window without local rewrite.
                            _ => Json(json!({
                                "id": "resp_wait_6",
                                "status": "completed",
                                "usage": { "input_tokens": remote_trigger / 2, "output_tokens": 50 },
                                "output": [
                                    {
                                        "type": "message",
                                        "role": "assistant",
                                        "content": [{ "type": "output_text", "text": "Waiting for checks; I will resume once they settle." }]
                                    }
                                ]
                            })),
                        }
                    }
                }),
            )
            .route(
                "/responses/compact",
                post(move || {
                    let compact_hits = compact_hits_srv.clone();
                    async move {
                        compact_hits.fetch_add(1, Ordering::SeqCst);
                        Json(json!({
                            "output": [
                                { "type": "compaction", "encrypted_content": "opaque_compacted_state" }
                            ]
                        }))
                    }
                }),
            ),
    )
    .await;

    let provider_cfg = openai_runtime_config(base_url);
    let provider: Arc<dyn AgentProvider> = Arc::new(
        OpenAiProvider::from_runtime_config_with_compaction_policy_and_context_window(
            &provider_cfg,
            "gpt-5.4",
            4_096,
            Some(prompt_budget_estimated_tokens + 32_000),
            dir.path(),
            holon_provider::provider::transports::OpenAiCompactionPolicy {
                trigger_input_tokens: remote_trigger,
            },
        )
        .unwrap(),
    );
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        provider,
        "default".into(),
        ContextConfig {
            compaction_trigger_estimated_tokens: prompt_budget_estimated_tokens * 85 / 100,
            compaction_keep_recent_estimated_tokens: 2_000,
            ..base_config
        },
    )
    .unwrap();
    super::support::isolate_test_user_home(&runtime);
    runtime
        .update_agent_state(|state| {
            state.active_workspace_entry = None;
            Ok(())
        })
        .await
        .unwrap();

    let before_seq = runtime.storage().latest_event_seq().unwrap().unwrap_or(0);
    let message = crate::types::MessageEnvelope::new(
        "default",
        crate::types::MessageKind::OperatorPrompt,
        crate::types::MessageOrigin::Operator {
            actor_id: Some("control".into()),
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        crate::types::Priority::Normal,
        crate::types::MessageBody::Text {
            text: "wait for https://github.com/holon-run/holon/issues/5773".into(),
        },
    )
    .with_admission(
        crate::types::MessageDeliverySurface::HttpControlPrompt,
        crate::types::AdmissionContext::ControlAuthenticated,
    );

    let mut runtime_task = tokio::spawn(runtime.clone().run());
    runtime.enqueue(message).await.unwrap();
    let settled = tokio::time::timeout(std::time::Duration::from_secs(15), async {
        loop {
            if !runtime
                .storage()
                .active_wait_conditions_for_agent("default")
                .unwrap()
                .is_empty()
            {
                break;
            }
            if runtime_task.is_finished() {
                panic!(
                    "runtime exited before final WaitFor settlement: {:#}",
                    (&mut runtime_task)
                        .await
                        .expect("runtime task join")
                        .expect_err("runtime unexpectedly completed")
                );
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await;
    if settled.is_err() {
        panic!(
            "timed out waiting for final WaitFor settlement; attempts={}; events={:#?}",
            attempts.load(Ordering::SeqCst),
            runtime.storage().read_recent_events(50).unwrap()
        );
    }
    runtime_task.abort();
    assert_eq!(compact_hits.load(Ordering::SeqCst), 1);

    let waits = runtime
        .storage()
        .active_wait_conditions_for_agent("default")
        .unwrap();
    assert_eq!(waits.len(), 1);
    assert_eq!(
        waits[0].subject_ref.as_deref(),
        Some("github:holon-run/holon#5773")
    );

    let captured = response_bodies.lock().unwrap();
    assert_eq!(captured.len(), 6);
    assert_eq!(
        captured[5]["tools"], captured[0]["tools"],
        "pending-report continuation wire tools must match round 1 verbatim"
    );

    let events = runtime
        .storage()
        .read_event_page_matching(
            None,
            Some(before_seq),
            usize::MAX,
            crate::storage::EventLogPageOrder::Asc,
            |_| true,
        )
        .unwrap()
        .events;

    assert!(
        !events
            .iter()
            .any(|event| event.kind == "turn_local_compaction_applied"),
        "pending-report continuation must keep active remote compaction window instead of triggering local compaction"
    );

    let round6 = events
        .iter()
        .find(|e| e.kind == "provider_round_completed" && e.data["round"] == 6)
        .expect("round 6 event");
    assert_eq!(
        round6.data["provider_request_diagnostics"]["request_lowering_mode"].as_str(),
        Some("incremental_continuation"),
        "round 6 diagnostics: {:?}",
        round6.data["provider_request_diagnostics"]
    );
    assert_eq!(
        round6.data["provider_request_diagnostics"]["incremental_continuation"]["fallback_reason"]
            .as_str(),
        None,
        "round 6 must not fall back on pending-report continuation: {:?}",
        round6.data["provider_request_diagnostics"]
    );
}
