//! End-to-end runtime verification for #5566:
//! - Per-round `provider_round_completed` telemetry (`estimated_input_tokens` and
//!   `estimation_scale_factor` when calibration is active).
//! - `ExecCommand` and `ExecCommandBatch` > 1,024 char spill to unique
//!   `tool-artifacts/exec-command-*.log`, slim `< 4 KB` SQLite `tool_executions.payload_json`
//!   with zero duplicate `tool-result-*.log`, full recovery via `MemoryGet`,
//!   same-Turn `ToolResultBlock` byte-identical cache stability, and
//!   `turn_content_deletion` -> `pending_artifact_deletions` fencing + cleanup.

use std::sync::Arc;

use anyhow::Result;
use async_trait::async_trait;
use holon_provider::provider::{
    AttemptTokenUsage, ConversationMessage, ModelBlock, ProviderTurnRequest, ProviderTurnResponse,
};
use serde_json::json;
use tempfile::tempdir;
use tokio::sync::Mutex;

use crate::config::AppConfig;
use crate::host::RuntimeHost;
use crate::memory::MemoryReadScope;
use crate::provider::AgentProvider;
use crate::runtime_db::turn_content_deletion::{
    delete_turn_content, pending_artifact_deletion_exists, pending_artifact_deletions,
};
use crate::types::{
    AuthorityClass, CommandTaskSpec, ExecCommandDuplicatePolicy, ExecCommandOutcome, MessageBody,
    MessageEnvelope, MessageKind, MessageOrigin, Priority,
};

struct SpillAndTelemetryProvider {
    calls: Mutex<usize>,
    requests: Mutex<Vec<ProviderTurnRequest>>,
    exec_script: String,
    batch_large_script: String,
    batch_small_cmd: String,
}

#[async_trait]
impl AgentProvider for SpillAndTelemetryProvider {
    fn transport_id(&self) -> Option<&'static str> {
        Some("anthropic_messages")
    }

    async fn complete_turn(&self, request: ProviderTurnRequest) -> Result<ProviderTurnResponse> {
        let est = holon_context::turn_local_projection::ProjectionInputEstimate::new(
            &request.prompt_frame,
            &request.conversation,
            &request.tools,
        );
        let actual_input = (est.original_tokens as u64).saturating_add(500).max(500);
        let mut calls = self.calls.lock().await;
        *calls += 1;
        let round = *calls;
        self.requests.lock().await.push(request);

        match round {
            1 => Ok(ProviderTurnResponse {
                normalized_token_usage: Some(AttemptTokenUsage::from_inclusive_input(
                    actual_input,
                    0,
                    0,
                    64,
                    None,
                )),
                blocks: vec![ModelBlock::ToolUse {
                    id: "call-exec-1".into(),
                    name: "ExecCommand".into(),
                    input: json!({
                        "cmd": self.exec_script,
                        "login": false
                    }),
                    kind: holon_provider::provider::ModelToolCallKind::Function,
                    provider_data: None,
                }],
                stop_reason: Some("tool_use".into()),
                input_tokens: actual_input,
                output_tokens: 64,
                cache_usage: None,
                provider_message_id: Some("msg-r1".into()),
                provider_request_id: Some("req-r1".into()),
                request_diagnostics: None,
            }),
            2 => Ok(ProviderTurnResponse {
                normalized_token_usage: Some(AttemptTokenUsage::from_inclusive_input(
                    actual_input,
                    0,
                    0,
                    64,
                    None,
                )),
                blocks: vec![ModelBlock::ToolUse {
                    id: "call-batch-2".into(),
                    name: "ExecCommandBatch".into(),
                    input: json!({
                        "login": false,
                        "items": [
                            { "cmd": self.batch_large_script },
                            { "cmd": self.batch_small_cmd }
                        ]
                    }),
                    kind: holon_provider::provider::ModelToolCallKind::Function,
                    provider_data: None,
                }],
                stop_reason: Some("tool_use".into()),
                input_tokens: actual_input,
                output_tokens: 64,
                cache_usage: None,
                provider_message_id: Some("msg-r2".into()),
                provider_request_id: Some("req-r2".into()),
                request_diagnostics: None,
            }),
            _ => Ok(ProviderTurnResponse {
                normalized_token_usage: Some(AttemptTokenUsage::from_inclusive_input(
                    actual_input,
                    0,
                    0,
                    48,
                    None,
                )),
                blocks: vec![ModelBlock::Text {
                    text: "Completed both ExecCommand and ExecCommandBatch inspections.".into(),
                }],
                stop_reason: Some("end_turn".into()),
                input_tokens: actual_input,
                output_tokens: 48,
                cache_usage: None,
                provider_message_id: Some("msg-r3".into()),
                provider_request_id: Some("req-r3".into()),
                request_diagnostics: None,
            }),
        }
    }
}

fn find_tool_result_content(request: &ProviderTurnRequest, tool_use_id: &str) -> Option<String> {
    request.conversation.iter().find_map(|msg| match msg {
        ConversationMessage::UserToolResults(results) => results
            .iter()
            .find(|r| r.tool_use_id == tool_use_id)
            .map(|r| r.content.clone()),
        _ => None,
    })
}

#[tokio::test]
async fn exec_command_and_batch_spill_slims_db_preserves_cache_recovers_and_cleans_up() -> Result<()>
{
    let home = tempdir()?;
    let workspace = tempdir()?;

    // Prepare deterministic 20,000+ char multi-line fixture files inside the workspace so
    // the shell commands are short and fast without shell argument escaping noise.
    let exec_stdout_lines: Vec<String> = (1..=450)
        .map(|i| format!("exec-line-{i:04}: deterministic_output_segment_for_5566_test"))
        .collect();
    let expected_exec_stdout = format!("{}\n", exec_stdout_lines.join("\n"));
    assert!(expected_exec_stdout.chars().count() > 20_000);
    let expected_exec_stderr = "stderr-warning: short diagnostic under 1KB\n";

    let batch_large_lines: Vec<String> = (1..=450)
        .map(|i| format!("batch-line-{i:04}: deterministic_batch_payload_for_5566_test"))
        .collect();
    let expected_batch_large_stdout = format!("{}\n", batch_large_lines.join("\n"));
    assert!(expected_batch_large_stdout.chars().count() > 20_000);
    let expected_batch_small_stdout = "tiny-batch-item-output-inline-only\n";

    let exec_fixture = workspace.path().join("exec_stdout.txt");
    let batch_fixture = workspace.path().join("batch_stdout.txt");
    std::fs::write(&exec_fixture, &expected_exec_stdout)?;
    std::fs::write(&batch_fixture, &expected_batch_large_stdout)?;

    let provider = Arc::new(SpillAndTelemetryProvider {
        calls: Mutex::new(0),
        requests: Mutex::new(Vec::new()),
        exec_script: format!(
            "cat '{}' && printf '%s' '{}' >&2 && exit 101",
            exec_fixture.display(),
            expected_exec_stderr
        ),
        batch_large_script: format!("cat '{}'", batch_fixture.display()),
        batch_small_cmd: format!("printf '%s' '{}'", expected_batch_small_stdout),
    });

    std::fs::write(
        home.path().join("config.json"),
        r#"{"model":{"default":"openai/gpt-5.4"}}"#,
    )?;
    let mut config = AppConfig::load_with_home(Some(home.path().to_path_buf()))?;
    config.user_home_dir = Some(home.path().to_path_buf());

    let host = RuntimeHost::new_with_provider(config, provider.clone())?;
    host.ensure_default_agent_identity()?;
    let agent_id = host.config().default_agent_id.clone();
    let runtime = host.default_runtime().await?;
    let message = MessageEnvelope::new(
        agent_id.clone(),
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "Run command spill and telemetry verification".into(),
        },
    );
    let _ = runtime.enqueue(message).await?;
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        let calls = *provider.calls.lock().await;
        let state = runtime.agent_state().await?;
        let has_settled_turn = host.runtime_db().with_read(|conn| {
            conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM turn_records WHERE agent_id = ?1 AND completed_at IS NOT NULL)",
                [&agent_id],
                |row| row.get::<_, bool>(0),
            )
            .map_err(anyhow::Error::from)
        })?;
        if calls >= 3
            && matches!(
                state.status,
                crate::types::AgentStatus::AwakeIdle | crate::types::AgentStatus::Asleep
            )
            && has_settled_turn
        {
            break;
        }
        anyhow::ensure!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for turn settlement (calls={calls}, status={:?}, has_settled_turn={has_settled_turn})",
            state.status
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }

    let requests = provider.requests.lock().await.clone();
    assert_eq!(requests.len(), 3, "expected 3 model rounds");

    // 1. Same-Turn ToolResultBlock rendering & byte-identical cache stability
    let r2_exec_block =
        find_tool_result_content(&requests[1], "call-exec-1").expect("round 1 tool result in r2");
    let r3_exec_block =
        find_tool_result_content(&requests[2], "call-exec-1").expect("round 1 tool result in r3");
    assert_eq!(
        r2_exec_block, r3_exec_block,
        "same-Turn Round 1 ToolResultBlock must remain byte-identical across subsequent rounds"
    );
    assert!(r2_exec_block.contains("Process exited with code 101"));
    assert!(r2_exec_block.contains("Output truncated (stdout: 450 lines,"));
    assert!(r2_exec_block.contains("stdout head (lines 1-"));
    assert!(r2_exec_block.contains("stdout tail (lines "));
    assert!(r2_exec_block.contains("exec-line-0450:"));
    assert!(r2_exec_block.contains("stderr-warning: short diagnostic under 1KB"));
    assert!(
        r2_exec_block.chars().count() > 1_024,
        "model-visible ToolResultBlock must render full Head+Tail budget, not 512-char persisted preview"
    );

    let r3_batch_block = find_tool_result_content(&requests[2], "call-batch-2")
        .expect("round 2 batch tool result in r3");
    assert!(r3_batch_block.contains("stdout head (lines 1-"));
    assert!(r3_batch_block.contains("stdout tail (lines "));
    assert!(r3_batch_block.contains("batch-line-0450:"));
    assert!(r3_batch_block.contains("tiny-batch-item-output-inline-only"));

    // 2. Per-round provider_round_completed telemetry includes estimated_input_tokens
    let events = runtime.storage().read_recent_events(200)?;
    let round_events: Vec<_> = events
        .iter()
        .filter(|event| event.kind == "provider_round_completed")
        .collect();
    assert_eq!(round_events.len(), 3);
    for (idx, event) in round_events.iter().enumerate() {
        let estimated = event.data["estimated_input_tokens"]
            .as_u64()
            .unwrap_or_default();
        assert!(
            estimated > 0,
            "round {} provider_round_completed missing positive estimated_input_tokens: {}",
            idx + 1,
            event.data
        );
    }
    assert!(
        round_events[1].data["estimation_scale_factor"]
            .as_f64()
            .is_some_and(|factor| factor >= 1.0),
        "calibrated round 2 must emit estimation_scale_factor: {}",
        round_events[1].data
    );

    // 3. SQLite payload slimming (< 4 KB) & zero duplicate tool-result-*.log artifacts
    let db = host.runtime_db();
    let rows: Vec<(String, String, String, String)> = db.with_read(|conn| {
        let mut stmt = conn.prepare(
            "SELECT evidence_id, json_extract(payload_json, '$.tool_name'), turn_id, payload_json
               FROM tool_executions
              WHERE agent_id = ?1
              ORDER BY created_at ASC",
        )?;
        let rows = stmt
            .query_map([&agent_id], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    })?;
    assert_eq!(
        rows.len(),
        2,
        "expected ExecCommand and ExecCommandBatch rows"
    );
    let (exec_id, exec_name, turn_id, exec_payload) = &rows[0];
    let (batch_id, batch_name, batch_turn_id, batch_payload) = &rows[1];
    assert_eq!(exec_name, "ExecCommand");
    assert_eq!(batch_name, "ExecCommandBatch");
    assert_eq!(turn_id, batch_turn_id);
    assert!(
        exec_payload.chars().count() <= 4_096,
        "ExecCommand tool_executions.payload_json must be <= 4,096 chars, got {} chars",
        exec_payload.chars().count()
    );
    assert!(
        batch_payload.chars().count() <= 4_096,
        "ExecCommandBatch tool_executions.payload_json must be <= 4,096 chars, got {} chars",
        batch_payload.chars().count()
    );

    let artifacts_dir = runtime.storage().data_dir().join("tool-artifacts");
    let artifact_files: Vec<String> = std::fs::read_dir(&artifacts_dir)?
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    assert!(
        !artifact_files
            .iter()
            .any(|name| name.starts_with("tool-result-")),
        "must not write duplicate tool-result-*.log envelopes, found: {artifact_files:?}"
    );
    let exec_stdout_files: Vec<_> = artifact_files
        .iter()
        .filter(|name| name.starts_with("exec-command-stdout-") && name.ends_with(".log"))
        .collect();
    assert_eq!(
        exec_stdout_files.len(),
        2,
        "expected exactly 2 spilled stdout artifacts (ExecCommand + Batch item 1; tiny streams inline), found: {artifact_files:?}"
    );
    assert!(
        !artifact_files
            .iter()
            .any(|name| name.starts_with("exec-command-stderr-")),
        "tiny stderr <= 1,024 chars must stay inline without artifact file: {artifact_files:?}"
    );

    // 4. MemoryGet recovers full 20,000+ char spilled streams AND inline tiny streams
    let exec_stdout_mem = runtime
        .get_memory_snapshot_scoped(
            &format!("tool_execution:{exec_id}:stdout"),
            MemoryReadScope::SelfAgent,
        )
        .await?
        .expect("ExecCommand stdout memory snapshot");
    assert_eq!(exec_stdout_mem.content, expected_exec_stdout);
    assert!(!exec_stdout_mem.truncated);

    let exec_stderr_mem = runtime
        .get_memory_snapshot_scoped(
            &format!("tool_execution:{exec_id}:stderr"),
            MemoryReadScope::SelfAgent,
        )
        .await?
        .expect("ExecCommand inline stderr memory snapshot");
    assert_eq!(exec_stderr_mem.content, expected_exec_stderr);
    assert!(!exec_stderr_mem.truncated);

    let batch_large_mem = runtime
        .get_memory_snapshot_scoped(
            &format!("tool_execution:{batch_id}:batch_item:1:stdout"),
            MemoryReadScope::SelfAgent,
        )
        .await?
        .expect("ExecCommandBatch item 1 stdout memory snapshot");
    assert_eq!(batch_large_mem.content, expected_batch_large_stdout);
    assert!(!batch_large_mem.truncated);

    let batch_small_mem = runtime
        .get_memory_snapshot_scoped(
            &format!("tool_execution:{batch_id}:batch_item:2:stdout"),
            MemoryReadScope::SelfAgent,
        )
        .await?
        .expect("ExecCommandBatch item 2 inline stdout memory snapshot");
    assert_eq!(batch_small_mem.content, expected_batch_small_stdout);
    assert!(!batch_small_mem.truncated);

    // 5. Deleting turn content enqueues both exec-command-*.log into
    //    pending_artifact_deletions, fences reads, and retention drain unlinks them.
    let deletion = delete_turn_content(db, &agent_id, turn_id, None, chrono::Utc::now())?
        .expect("turn content deletion should succeed");
    assert!(!deletion.already_deleted);

    let pending = pending_artifact_deletions(db)?;
    assert_eq!(
        pending.len(),
        2,
        "both exec-command-stdout-*.log files must enter pending_artifact_deletions: {pending:?}"
    );
    for file_name in &exec_stdout_files {
        let rel = format!("tool-artifacts/{file_name}");
        assert!(
            pending_artifact_deletion_exists(db, Some(&agent_id), &rel)?,
            "expected {rel} to be fenced in pending_artifact_deletions"
        );
    }

    host.drain_pending_artifact_deletions().await;
    assert!(
        pending_artifact_deletions(db)?.is_empty(),
        "drain_pending_artifact_deletions must clear pending rows after unlink"
    );
    for file_name in &exec_stdout_files {
        assert!(
            !artifacts_dir.join(file_name).exists(),
            "expected {file_name} to be unlinked from tool-artifacts/"
        );
    }

    Ok(())
}

#[tokio::test]
async fn exec_command_boundary_zero_budget_large_stream_and_multibyte_batch() -> Result<()> {
    let dir = tempfile::tempdir()?;
    std::fs::write(
        dir.path().join("config.json"),
        r#"{"model":{"default":"openai/gpt-5.4"}}"#,
    )?;
    let mut config = AppConfig::load_with_home(Some(dir.path().to_path_buf()))?;
    config.user_home_dir = Some(dir.path().to_path_buf());
    let provider = Arc::new(SpillAndTelemetryProvider {
        calls: Mutex::new(0),
        requests: Mutex::new(Vec::new()),
        exec_script: String::new(),
        batch_large_script: String::new(),
        batch_small_cmd: String::new(),
    });
    let host = RuntimeHost::new_with_provider(config, provider)?;
    host.ensure_default_agent_identity()?;
    let runtime = host.default_runtime().await?;
    let workspace = dir.path().join("workspace");
    std::fs::create_dir_all(&workspace)?;

    let exec_spec = |cmd: String, max_output_tokens: Option<u64>| CommandTaskSpec {
        cmd,
        workdir: Some(workspace.to_string_lossy().into_owned()),
        shell: None,
        login: false,
        tty: false,
        yield_time_ms: 10_000,
        max_output_tokens,
        accepts_input: false,
        terminal_reentry: false,
    };

    // 1. Exact 1,024-char boundary stays inline (no artifact); 1,025 chars spills once.
    let inline_1024 = runtime
        .execute_exec_command_with_capture(
            exec_spec(
                "python3 -c 'import sys; sys.stdout.write(\"a\" * 1024)'".into(),
                None,
            ),
            ExecCommandDuplicatePolicy::StartNew,
            &AuthorityClass::OperatorInstruction,
            None,
            None,
            None,
        )
        .await?;
    match &inline_1024.result.outcome {
        ExecCommandOutcome::Completed {
            stdout_preview,
            truncated,
            stdout_total_chars,
            artifacts,
            stdout_artifact,
            ..
        } => {
            assert!(!truncated, "1,024 chars must stay inline");
            assert_eq!(*stdout_total_chars, Some(1_024));
            assert_eq!(stdout_preview.as_deref().map(str::len), Some(1_024));
            assert!(artifacts.is_empty());
            assert!(stdout_artifact.is_none());
        }
        other => panic!("expected Completed, got {other:?}"),
    }

    let spill_1025 = runtime
        .execute_exec_command_with_capture(
            exec_spec(
                "python3 -c 'import sys; sys.stdout.write(\"b\" * 1025)'".into(),
                None,
            ),
            ExecCommandDuplicatePolicy::StartNew,
            &AuthorityClass::OperatorInstruction,
            None,
            None,
            None,
        )
        .await?;
    match &spill_1025.result.outcome {
        ExecCommandOutcome::Completed {
            stdout_preview,
            truncated,
            stdout_total_chars,
            artifacts,
            stdout_artifact,
            ..
        } => {
            assert!(*truncated, "1,025 chars must spill");
            assert_eq!(*stdout_total_chars, Some(1_025));
            assert_eq!(stdout_preview.as_deref().map(str::len), Some(512));
            assert_eq!(artifacts.len(), 1);
            assert_eq!(*stdout_artifact, Some(0));
            let saved =
                std::fs::read_to_string(runtime.storage().data_dir().join(&artifacts[0].path))?;
            assert_eq!(saved.len(), 1_025);
        }
        other => panic!("expected Completed, got {other:?}"),
    }

    // 2. max_output_tokens = Some(0) is treated as unspecified (falls back to default budget).
    let zero_tokens = runtime
        .execute_exec_command_with_capture(
            exec_spec("python3 -c 'print(\"hello-zero-budget\")'".into(), Some(0)),
            ExecCommandDuplicatePolicy::StartNew,
            &AuthorityClass::OperatorInstruction,
            None,
            None,
            None,
        )
        .await?;
    match &zero_tokens.result.outcome {
        ExecCommandOutcome::Completed {
            stdout_preview,
            truncated,
            artifacts,
            ..
        } => {
            assert!(!truncated, "max_output_tokens=0 must not force spill");
            assert_eq!(stdout_preview.as_deref(), Some("hello-zero-budget\n"));
            assert!(artifacts.is_empty());
        }
        other => panic!("expected Completed, got {other:?}"),
    }
    assert_eq!(
        zero_tokens
            .capture
            .as_ref()
            .and_then(|c| c.requested_max_output_tokens),
        None
    );

    // 3. >128k chars output (3,000 lines * 50 chars = 150,000 chars) preserves complete raw stream,
    //    exact totals, true head preview, and true head+tail model rendering.
    let large_150k = runtime
        .execute_exec_command_with_capture(
            exec_spec(
                "python3 -c 'import sys; sys.stdout.write(\"\".join(f\"L{i:04d}:\" + \"x\" * 43 + \"\\n\" for i in range(1, 3001)))'".into(),
                None,
            ),
            ExecCommandDuplicatePolicy::StartNew,
            &AuthorityClass::OperatorInstruction,
            None,
            None,
            None,
        )
        .await?;
    match &large_150k.result.outcome {
        ExecCommandOutcome::Completed {
            stdout_preview,
            truncated,
            stdout_total_lines,
            stdout_total_chars,
            artifacts,
            stdout_artifact,
            ..
        } => {
            assert!(*truncated);
            assert_eq!(*stdout_total_lines, Some(3_000));
            assert_eq!(*stdout_total_chars, Some(150_000));
            let preview = stdout_preview.as_deref().expect("stdout preview");
            assert!(
                preview.starts_with("L0001:"),
                "preview must start at true line 1, got: {:?}",
                &preview[..preview.len().min(40)]
            );
            assert_eq!(preview.chars().count(), 512);
            let artifact_path = &artifacts[stdout_artifact.expect("stdout artifact")].path;
            let saved = std::fs::read_to_string(runtime.storage().data_dir().join(artifact_path))?;
            assert_eq!(saved.len(), 150_000);
            assert!(saved.starts_with("L0001:"));
            assert!(saved.ends_with(&format!("L3000:{}\n", "x".repeat(43))));
        }
        other => panic!("expected Completed, got {other:?}"),
    }
    let capture = large_150k.capture.as_ref().expect("in-memory capture");
    assert_eq!(
        capture.stdout.as_deref().map(str::len),
        Some(150_000),
        "in-memory capture must retain complete >128k stream"
    );

    // 4. Spilled ExecCommandBatch with multibyte UTF-8 previews trims previews down
    //    to fit <= 4,096 chars when metadata allows (3 items: > 5,000 chars untrimmed)
    //    and shrinks 12-item spilled previews below the old 64-char floor.
    let multibyte_fixture = workspace.join("mb.txt");
    std::fs::write(
        &multibyte_fixture,
        format!("中文输出:{}\n", "汉".repeat(1_200)),
    )?;
    let exec_ctx = crate::tool::spec::ToolExecutionContext::default();
    let make_batch_items = |count: usize| -> serde_json::Value {
        let items: Vec<serde_json::Value> = (0..count)
            .map(|_| {
                serde_json::json!({
                    "cmd": "cat mb.txt",
                    "workdir": workspace.to_string_lossy().into_owned(),
                })
            })
            .collect();
        serde_json::json!({ "items": items })
    };

    let three_item_outcome = crate::tool::tools::exec_command_batch::execute(
        &runtime,
        "default",
        &AuthorityClass::OperatorInstruction,
        &make_batch_items(3),
        &exec_ctx,
    )
    .await?;
    let three_pretty = serde_json::to_string_pretty(&three_item_outcome.envelope)?;
    assert!(
        three_pretty.chars().count() <= 4_096,
        "3-item multibyte spilled batch envelope must fit <= 4,096 chars, got {}:\n{three_pretty}",
        three_pretty.chars().count()
    );
    let three_result: holon_domain::ExecCommandBatchResult = serde_json::from_value(
        three_item_outcome
            .envelope
            .result
            .clone()
            .expect("batch result"),
    )?;
    for item in &three_result.items {
        let exec = item.result.as_ref().expect("item result");
        match &exec.outcome {
            ExecCommandOutcome::Completed {
                stdout_preview,
                stdout_artifact,
                ..
            } => {
                assert!(stdout_artifact.is_some());
                let preview = stdout_preview.as_deref().expect("trimmed preview");
                assert!(preview.starts_with("中文输出:"));
                assert!(preview.chars().count() < 512);
            }
            other => panic!("expected Completed item, got {other:?}"),
        }
    }

    let twelve_item_outcome = crate::tool::tools::exec_command_batch::execute(
        &runtime,
        "default",
        &AuthorityClass::OperatorInstruction,
        &make_batch_items(12),
        &exec_ctx,
    )
    .await?;
    let twelve_result: holon_domain::ExecCommandBatchResult = serde_json::from_value(
        twelve_item_outcome
            .envelope
            .result
            .clone()
            .expect("batch result"),
    )?;
    assert_eq!(twelve_result.items.len(), 12);
    for item in &twelve_result.items {
        let exec = item.result.as_ref().expect("item result");
        match &exec.outcome {
            ExecCommandOutcome::Completed {
                stdout_preview,
                stdout_artifact,
                ..
            } => {
                assert!(stdout_artifact.is_some());
                assert!(
                    stdout_preview.as_deref().map_or(0, |s| s.chars().count()) < 64,
                    "12-item spilled batch must shrink previews below old 64-char floor"
                );
            }
            other => panic!("expected Completed item, got {other:?}"),
        }
    }

    Ok(())
}
