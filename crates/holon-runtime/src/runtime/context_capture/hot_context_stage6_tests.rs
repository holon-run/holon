use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc, Mutex,
};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use chrono::Utc;

use super::*;
use crate::{
    host::RuntimeHost,
    provider::{AgentProvider, ProviderTurnRequest, ProviderTurnResponse},
    runtime::{
        scheduler_executor::{RunLoopPoll, ScheduledMessage, SchedulerDecisionExecutor},
        tests::support::{context_config, StubProvider},
    },
    runtime_db::{
        cached_scoped_evidence_reader::{PreviewAgentDeletingOrRetiredError, PreviewDeletionFence},
        turn_content_deletion::delete_turn_content,
    },
    types::{
        AuthorityClass, MessageBody, MessageEnvelope, MessageKind, MessageOrigin, Priority,
        QueueEntryRecord, QueueEntryStatus, ToolExecutionRecord, ToolExecutionStatus,
        TranscriptEntry, TranscriptEntryKind, TurnRecord, TurnTerminalKind, TurnTerminalSummary,
    },
};

struct RecordingProvider {
    replies: Vec<String>,
    calls: AtomicUsize,
    seen_requests: Mutex<Vec<ProviderTurnRequest>>,
}

impl RecordingProvider {
    fn new(replies: impl IntoIterator<Item = &'static str>) -> Self {
        Self {
            replies: replies.into_iter().map(str::to_owned).collect(),
            calls: AtomicUsize::new(0),
            seen_requests: Mutex::new(Vec::new()),
        }
    }

    fn call_count(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

#[async_trait::async_trait]
impl AgentProvider for RecordingProvider {
    async fn complete_turn(&self, request: ProviderTurnRequest) -> Result<ProviderTurnResponse> {
        let index = self.calls.fetch_add(1, Ordering::SeqCst);
        self.seen_requests.lock().unwrap().push(request.clone());
        let reply = self
            .replies
            .get(index)
            .cloned()
            .unwrap_or_else(|| format!("stage6-reply-{index}"));
        StubProvider::new(&reply).complete_turn(request).await
    }

    fn configured_model_refs(&self) -> Vec<String> {
        vec!["openai/gpt-5.4".into()]
    }
}

async fn stage6_host(
    replies: impl IntoIterator<Item = &'static str>,
) -> Result<(
    tempfile::TempDir,
    RuntimeHost,
    RuntimeHandle,
    Arc<RecordingProvider>,
)> {
    let home = tempfile::tempdir()?;
    std::fs::write(
        home.path().join("config.json"),
        r#"{"model":{"default":"openai/gpt-5.4"}}"#,
    )?;
    let mut config = crate::config::AppConfig::load_with_home(Some(home.path().to_path_buf()))?;
    config.user_home_dir = None;
    let provider = Arc::new(RecordingProvider::new(replies));
    let host = RuntimeHost::new_with_provider(config, provider.clone())?;
    let runtime = host.default_runtime().await?;
    runtime.wait_for_bootstrap().await?;
    runtime.await_initial_resources().await;
    Ok((home, host, runtime, provider))
}

async fn strip_resident_input_evidence(runtime: &RuntimeHandle) -> Result<()> {
    let mut owner = runtime.inner.mutation_owner.reserve().await?;
    let old = owner
        .capture_ready_snapshot()?
        .context("expected ready root")?;
    owner.begin(crate::ids::audit_event_id())?;
    owner.committed_prepared_with_scheduling_domains(
        old.state.clone(),
        old.episodes.clone(),
        None,
        old.work.clone(),
        old.tasks.clone(),
        old.scheduling.clone(),
    )?;
    let stripped = owner.publish(old.state.clone())?;
    assert!(stripped.scheduler_observer.is_none());
    Ok(())
}

async fn run_operator_turn(
    runtime: &RuntimeHandle,
    agent_id: &str,
    prompt_text: &str,
) -> Result<String> {
    let before_index = runtime.agent_state().await?.turn_index;
    let accepted = runtime
        .enqueue(MessageEnvelope::new(
            agent_id,
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: Some("stage6-test".into()),
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: prompt_text.to_owned(),
            },
        ))
        .await?;
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let state = runtime.agent_state().await?;
            if state.turn_index > before_index
                && state.current_run_id.is_none()
                && runtime
                    .runtime_db()
                    .queue_entries()
                    .latest(&accepted.id)?
                    .is_some_and(|entry| entry.status == QueueEntryStatus::Processed)
            {
                let target_index = i64::try_from(state.turn_index)?;
                let agent_id_owned = agent_id.to_owned();
                let turn_id = runtime.runtime_db().with_read(|conn| {
                    Ok(conn.query_row(
                        "SELECT turn_id FROM turn_records WHERE agent_id = ?1 AND turn_index = ?2",
                        rusqlite::params![agent_id_owned, target_index],
                        |row| row.get::<_, String>(0),
                    )?)
                })?;
                return Ok::<String, anyhow::Error>(turn_id);
            }
            tokio::task::yield_now().await;
        }
    })
    .await?
}

#[tokio::test]
async fn hot_admission_and_execution_complete_turns_without_resident_input_evidence_across_warm_evicted_and_unrelated_queue_appends(
) -> Result<()> {
    let (_home, host, runtime, provider) = stage6_host([
        "STAGE6_REPLY_ONE_111",
        "STAGE6_REPLY_TWO_222",
        "STAGE6_REPLY_THREE_333",
    ])
    .await?;
    let agent_id = runtime.agent_id().await?;

    // Strip `AgentSnapshot.input_evidence` before running real turns to prove
    // scheduler poll, Admission, `begin_dispatch_turn`, Execution prompt capture,
    // and turn settlement never re-populate or require `AgentSnapshot.input_evidence`.
    {
        let _run_loop = runtime.pause_run_loop_for_monitor_test().await;
        strip_resident_input_evidence(&runtime).await?;
    }

    let _turn1 = run_operator_turn(&runtime, &agent_id, "STAGE6_USER_ONE_111").await?;
    let _turn2 = run_operator_turn(&runtime, &agent_id, "STAGE6_USER_TWO_222").await?;
    assert_eq!(provider.call_count(), 2);
    // Stage 6/7 preserves only bounded `SchedulerObserverFacts` (`<= 17` recent
    // briefs + active work execution records) so memory-only observers
    // (`operator_state`, `agent_summary`) succeed without storing any resident
    // Turn, Transcript, Tool, or Message history on `AgentSnapshot`.
    let post_turn_state = runtime.operator_state_read_projection(10, 10).await?;
    assert_eq!(post_turn_state.agent.agent.id, agent_id);
    if let Some(observer) = runtime
        .inner
        .mutation_owner
        .capture()?
        .unwrap()
        .scheduler_observer
        .as_ref()
    {
        assert!(
            observer.recent_briefs.len() <= crate::runtime::scheduler::SCHEDULER_BRIEF_LIMIT,
            "SchedulerObserverFacts.recent_briefs must stay bounded to SCHEDULER_BRIEF_LIMIT"
        );
    }

    // Pause the run loop and strip `AgentSnapshot.input_evidence` to verify
    // Ready Admission + Execution directly with `input_evidence == None` across
    // warm cache, freshly evicted cache, and concurrent unclaimed queue appends.
    let run_loop = runtime.pause_run_loop_for_monitor_test().await;
    strip_resident_input_evidence(&runtime).await?;
    let refresh = runtime.hold_resource_refresh_for_test().await?;
    let accepted = runtime
        .enqueue(MessageEnvelope::new(
            &agent_id,
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: Some("stage6-claim".into()),
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: "STAGE6_CLAIMED_TURN_333".into(),
            },
        ))
        .await?;

    // 1. Warm Admission first, then claim & start the turn while
    //    `AgentSnapshot.input_evidence == None`.
    let pre_claim_root = runtime.inner.mutation_owner.capture()?.unwrap();
    assert!(pre_claim_root.scheduler_observer.is_none());
    let warm_proj = runtime
        .prepare_input_projection(
            &accepted,
            &pre_claim_root.state,
            None,
            Some(&pre_claim_root),
        )
        .await?
        .context("expected warm Ready Admission fit")?;

    let RunLoopPoll::Message(scheduled) = SchedulerDecisionExecutor::new(&runtime).poll().await?
    else {
        anyhow::bail!("scheduler did not claim accepted operator prompt");
    };
    assert_eq!(scheduled.message.id, accepted.id);
    let continuation = scheduled.dispatch_plan.continuation_resolution.as_ref();
    let (turn_id, _) = runtime
        .begin_dispatch_turn(
            &scheduled.message,
            None,
            None,
            scheduled
                .dispatch_plan
                .execution_admission_provenance
                .clone(),
            &scheduled.dispatch_plan.prior_closure,
        )
        .await?;
    // In-turn memory-only observer (`GetAgent` / `operator_state`) succeeds right
    // after `begin_dispatch_turn` without hydrating historical turns; stripping
    // `AgentSnapshot.input_evidence` afterward proves Execution prompt capture
    // never depends on `AgentSnapshot.input_evidence`.
    assert_eq!(
        runtime
            .operator_state_read_projection(10, 10)
            .await?
            .agent
            .agent
            .id,
        agent_id
    );
    strip_resident_input_evidence(&runtime).await?;

    let warm_exec = runtime
        .prepare_loaded_context_prompt(&scheduled.message, continuation, None, &turn_id, None)
        .await?;

    // 2. Append unrelated unclaimed OperatorInstruction and ExternalEvidence
    //    messages directly to SQLite outside `MutationOwner` so `queue_entries`
    //    advances without changing the held `AgentSnapshot`, then verify BOTH
    //    Ready Admission and Ready Execution while `MutationOwner` is held.
    let unclaimed_op = MessageEnvelope::new(
        &agent_id,
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: Some("unclaimed-op".into()),
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "STAGE6_UNCLAIMED_OPERATOR_LEAK_SENTINEL_901".into(),
        },
    );
    let unclaimed_ext = MessageEnvelope::new(
        &agent_id,
        MessageKind::WebhookEvent,
        MessageOrigin::Webhook {
            source: "github".into(),
            event_type: Some("issue_comment".into()),
        },
        AuthorityClass::ExternalEvidence,
        Priority::Normal,
        MessageBody::Text {
            text: "STAGE6_UNCLAIMED_EXTERNAL_LEAK_SENTINEL_902".into(),
        },
    );
    for unclaimed in [&unclaimed_op, &unclaimed_ext] {
        runtime.storage().append_message(unclaimed)?;
        runtime.storage().append_queue_entry(&QueueEntryRecord {
            message_id: unclaimed.id.clone(),
            agent_id: agent_id.clone(),
            priority: unclaimed.priority.clone(),
            status: QueueEntryStatus::Queued,
            created_at: unclaimed.created_at,
            updated_at: Utc::now(),
        })?;
    }

    let held_owner = runtime.inner.mutation_owner.reserve().await?;
    let held_root = held_owner.capture_ready_snapshot()?.unwrap();
    let misses_before_ready = runtime.runtime_db().evidence_cache().stats().misses;
    let ready_proj = runtime
        .prepare_input_projection(&accepted, &held_root.state, None, Some(&held_root))
        .await?
        .context("expected Ready Admission fit while owner is held after unclaimed queue append")?;
    assert!(
        !ready_proj.rendered.is_empty() && !warm_proj.rendered.is_empty(),
        "Ready Admission projection must render non-empty input"
    );
    let ready_warm_exec = runtime
        .prepare_loaded_context_prompt(&scheduled.message, continuation, None, &turn_id, None)
        .await?;
    assert_eq!(
        runtime.runtime_db().evidence_cache().stats().misses,
        misses_before_ready,
        "warm Ready Admission + Execution must incur zero VersionedEvidenceCache body misses"
    );
    runtime.runtime_db().evidence_cache().evict_agent(&agent_id);
    let ready_evicted_exec = runtime
        .prepare_loaded_context_prompt(&scheduled.message, continuation, None, &turn_id, None)
        .await?;
    drop(held_owner);

    assert_eq!(
        ready_warm_exec.rendered_system_prompt,
        ready_evicted_exec.rendered_system_prompt
    );
    assert_eq!(
        ready_warm_exec.rendered_context_attachment,
        ready_evicted_exec.rendered_context_attachment
    );
    assert_eq!(
        warm_exec.rendered_context_attachment,
        ready_warm_exec.rendered_context_attachment
    );
    for expected in [
        "STAGE6_USER_ONE_111",
        "STAGE6_REPLY_ONE_111",
        "STAGE6_USER_TWO_222",
        "STAGE6_REPLY_TWO_222",
        "STAGE6_CLAIMED_TURN_333",
    ] {
        assert!(
            ready_warm_exec.render_dump().contains(expected),
            "missing expected committed history {expected:?}"
        );
    }
    for forbidden in [
        "STAGE6_UNCLAIMED_OPERATOR_LEAK_SENTINEL_901",
        "STAGE6_UNCLAIMED_EXTERNAL_LEAK_SENTINEL_902",
    ] {
        assert!(
            !ready_warm_exec.render_dump().contains(forbidden),
            "unclaimed queued input {forbidden:?} leaked into Execution prompt"
        );
    }

    drop((refresh, scheduled, run_loop));
    host.shutdown().await?;
    Ok(())
}

async fn execute_claimed_turn_to_settlement(
    runtime: RuntimeHandle,
    scheduled: ScheduledMessage,
) -> Result<()> {
    let message = scheduled.message.clone();
    let original_run_id = scheduled
        .running_state
        .current_run_id
        .clone()
        .context("scheduled message has no original run identity")?;
    let processing_started = Instant::now();
    let original_completion = scheduled.run_completion.lease();
    let processing_result = runtime
        .process_message_with_plan_deferred(
            scheduled.message,
            scheduled.dispatch_plan,
            &scheduled.scheduler_decision,
        )
        .await;
    let settlement = runtime
        .finish_scheduled_message_processing(
            &message,
            &original_run_id,
            processing_started,
            processing_result,
        )
        .await;
    drop(scheduled.run_completion);
    runtime
        .finish_original_stopped_dispatch(original_completion)
        .await?;
    settlement
}

#[tokio::test]
async fn pre_send_deletion_fence_aborts_provider_dispatch_on_concurrent_turn_deletion_tombstone_prune_and_agent_deletion(
) -> Result<()> {
    // Subcase A:
    // 1) Idle `delete_turn_content` bumps `TURN_CONTENT_DELETION_SEQUENCE_DOMAIN`
    //    (`0 -> 1`), preserves Ready Admission after the out-of-band working-memory
    //    scrub, and scrubs deleted turn content from the next turn;
    // 2) Concurrent turn-content deletion watermark advance right before
    //    `complete_turn_with_timing` aborts provider dispatch (`0` HTTP calls for
    //    the invalidated turn) and settles the claimed run idempotently as
    //    `Aborted` without re-dispatching (#5947).
    {
        let (_home, host, runtime, provider) = stage6_host([
            "STAGE6_DELETED_REPLY_500",
            "STAGE6_HISTORY_REPLY_501",
            "STAGE6_NEVER_SENT_REPLY_502",
        ])
        .await?;
        let agent_id = runtime.agent_id().await?;
        let turn0_id = run_operator_turn(&runtime, &agent_id, "STAGE6_DELETED_USER_500").await?;
        let turn1_id = run_operator_turn(&runtime, &agent_id, "STAGE6_HISTORY_USER_501").await?;
        assert_eq!(provider.call_count(), 2);

        let run_loop = runtime.pause_run_loop_for_monitor_test().await;
        let db = host.runtime_db();
        let deletion = delete_turn_content(&db, &agent_id, &turn0_id, None, Utc::now())?
            .expect("idle delete_turn_content should delete turn0");
        assert!(!deletion.already_deleted);
        let seq_after_idle_delete: i64 = db.with_read(|conn| {
            Ok(conn.query_row(
                "SELECT last_value FROM runtime_sequences WHERE domain = ?1 AND scope_key = ?2",
                rusqlite::params![
                    crate::runtime_db::cached_scoped_evidence_reader::TURN_CONTENT_DELETION_SEQUENCE_DOMAIN,
                    holon_storage::sequences::agent_sequence_scope(&agent_id),
                ],
                |row| row.get(0),
            )?)
        })?;
        assert_eq!(seq_after_idle_delete, 1);

        let accepted = runtime
            .enqueue(MessageEnvelope::new(
                &agent_id,
                MessageKind::OperatorPrompt,
                MessageOrigin::Operator {
                    actor_id: Some("stage6-race".into()),
                    actor_display_name: None,
                },
                AuthorityClass::OperatorInstruction,
                Priority::Normal,
                MessageBody::Text {
                    text: "STAGE6_INFLIGHT_TURN_502".into(),
                },
            ))
            .await?;
        // Ready Admission succeeds cleanly after idle `delete_turn_content`.
        {
            let root = runtime.inner.mutation_owner.capture()?.unwrap();
            let proj = runtime
                .prepare_input_projection(&accepted, &root.state, None, Some(&root))
                .await?;
            assert!(proj.is_some());
        }

        let checkpoint = Arc::clone(db.provider_before_send_checkpoint_for_tests());
        checkpoint.armed.store(true, Ordering::SeqCst);

        let RunLoopPoll::Message(scheduled) =
            SchedulerDecisionExecutor::new(&runtime).poll().await?
        else {
            anyhow::bail!("scheduler did not claim turn 502");
        };
        assert_eq!(scheduled.message.id, accepted.id);
        let turn_task = tokio::spawn(execute_claimed_turn_to_settlement(
            runtime.clone(),
            scheduled,
        ));

        tokio::time::timeout(Duration::from_secs(5), checkpoint.reached.notified()).await?;
        // At this point `EffectivePrompt` and `ProviderTurnRequest` are already
        // constructed in memory and paused immediately before provider HTTP send.
        assert_eq!(provider.call_count(), 2);

        // Advance the turn-content deletion watermark concurrently on `turn1_id`
        // (leaving active turn 502's frozen `dispatch_memory_checkpoints` baseline intact).
        let agent_id_for_del = agent_id.clone();
        let turn1_for_del = turn1_id.clone();
        let deleted_at = holon_storage::codec::timestamp(Utc::now());
        db.transaction(|tx| {
            let _ = holon_storage::sequences::allocate_runtime_sequence_tx(
                tx,
                crate::runtime_db::cached_scoped_evidence_reader::TURN_CONTENT_DELETION_SEQUENCE_DOMAIN,
                &holon_storage::sequences::agent_sequence_scope(&agent_id_for_del),
            )?;
            tx.execute(
                "UPDATE turn_records SET content_deleted_at = ?3
                  WHERE agent_id = ?1 AND turn_id = ?2",
                rusqlite::params![agent_id_for_del, turn1_for_del, deleted_at],
            )?;
            Ok(())
        })?;

        checkpoint.release.notify_one();

        tokio::time::timeout(Duration::from_secs(10), turn_task).await???;
        assert_eq!(
            provider.call_count(),
            2,
            "provider.complete_turn must NOT be called after concurrent turn-deletion watermark advance"
        );
        let settled = runtime
            .runtime_db()
            .queue_entries()
            .latest(&accepted.id)?
            .context("expected queue entry for turn 502")?;
        assert_eq!(settled.status, QueueEntryStatus::Aborted);
        assert!(runtime.agent_state().await?.current_run_id.is_none());
        drop(run_loop);
        host.shutdown().await?;
    }

    // Subcase B: Concurrent `input_evidence_prune_tombstones` commit right before
    // provider HTTP send aborts dispatch (`0` new provider calls).
    {
        let (_home, host, runtime, provider) =
            stage6_host(["STAGE6_PRUNE_REPLY_601", "STAGE6_NEVER_SENT_REPLY_602"]).await?;
        let agent_id = runtime.agent_id().await?;
        let _turn1_id = run_operator_turn(&runtime, &agent_id, "STAGE6_PRUNE_USER_601").await?;
        assert_eq!(provider.call_count(), 1);

        let run_loop = runtime.pause_run_loop_for_monitor_test().await;
        let db = host.runtime_db();
        let checkpoint = Arc::clone(db.provider_before_send_checkpoint_for_tests());
        checkpoint.armed.store(true, Ordering::SeqCst);

        let accepted = runtime
            .enqueue(MessageEnvelope::new(
                &agent_id,
                MessageKind::OperatorPrompt,
                MessageOrigin::Operator {
                    actor_id: Some("stage6-prune-race".into()),
                    actor_display_name: None,
                },
                AuthorityClass::OperatorInstruction,
                Priority::Normal,
                MessageBody::Text {
                    text: "STAGE6_PRUNE_INFLIGHT_602".into(),
                },
            ))
            .await?;
        let RunLoopPoll::Message(scheduled) =
            SchedulerDecisionExecutor::new(&runtime).poll().await?
        else {
            anyhow::bail!("scheduler did not claim turn 602");
        };
        assert_eq!(scheduled.message.id, accepted.id);
        let turn_task = tokio::spawn(execute_claimed_turn_to_settlement(
            runtime.clone(),
            scheduled,
        ));

        tokio::time::timeout(Duration::from_secs(5), checkpoint.reached.notified()).await?;
        assert_eq!(provider.call_count(), 1);

        let incarnation = i64::try_from(runtime.inner.identity_incarnation)?;
        let agent_id_for_prune = agent_id.clone();
        db.transaction(|tx| {
            tx.execute(
                "INSERT INTO input_evidence_prune_tombstones
                   (agent_id, identity_incarnation, family, record_id, prune_revision)
                 VALUES (?1, ?2, 'brief', 'pruned-brief-stage6', 1)",
                rusqlite::params![agent_id_for_prune, incarnation],
            )?;
            Ok(())
        })?;

        checkpoint.release.notify_one();

        tokio::time::timeout(Duration::from_secs(10), turn_task).await???;
        assert_eq!(
            provider.call_count(),
            1,
            "provider.complete_turn must NOT be called after concurrent prune tombstone commit"
        );
        let settled = runtime
            .runtime_db()
            .queue_entries()
            .latest(&accepted.id)?
            .context("expected queue entry for turn 602")?;
        assert_eq!(settled.status, QueueEntryStatus::Aborted);
        assert!(runtime.agent_state().await?.current_run_id.is_none());
        drop(run_loop);
        host.shutdown().await?;
    }

    // Subcase C: Active `agent_deletion_jobs` / `Deleting` transition right
    // before provider HTTP send aborts dispatch (`0` provider calls), settles
    // the claimed run as `Aborted`, and rejects subsequent
    // `prepare_loaded_context_prompt` closed with `PreviewAgentDeletingOrRetiredError`.
    {
        let (_home, host, _default_runtime, provider) =
            stage6_host(["STAGE6_NEVER_SENT_DELETING_701"]).await?;
        let del_agent = "stage6-del-race";
        host.create_public_named_agent(del_agent, None, None, None)
            .await?;
        let del_runtime = host.get_public_agent(del_agent).await?;
        del_runtime.wait_for_bootstrap().await?;
        del_runtime.await_initial_resources().await;

        let run_loop = del_runtime.pause_run_loop_for_monitor_test().await;
        let db = host.runtime_db();
        let checkpoint = Arc::clone(db.provider_before_send_checkpoint_for_tests());
        checkpoint.armed.store(true, Ordering::SeqCst);

        let accepted = del_runtime
            .enqueue(MessageEnvelope::new(
                del_agent,
                MessageKind::OperatorPrompt,
                MessageOrigin::Operator {
                    actor_id: Some("stage6-delete-agent-race".into()),
                    actor_display_name: None,
                },
                AuthorityClass::OperatorInstruction,
                Priority::Normal,
                MessageBody::Text {
                    text: "STAGE6_DELETING_AGENT_INFLIGHT_701".into(),
                },
            ))
            .await?;
        let RunLoopPoll::Message(scheduled) =
            SchedulerDecisionExecutor::new(&del_runtime).poll().await?
        else {
            anyhow::bail!("scheduler did not claim turn 701");
        };
        assert_eq!(scheduled.message.id, accepted.id);
        let turn_task = tokio::spawn(execute_claimed_turn_to_settlement(
            del_runtime.clone(),
            scheduled,
        ));

        tokio::time::timeout(Duration::from_secs(5), checkpoint.reached.notified()).await?;
        assert_eq!(provider.call_count(), 0);

        let now_str = holon_storage::codec::timestamp(Utc::now());
        db.transaction(|tx| {
            tx.execute(
                "INSERT INTO agent_deletion_jobs (
                     deletion_id, agent_id, status, phase, created_at, updated_at,
                     completed_at, payload_json
                 ) VALUES (
                     'del-job-stage6', ?1, 'pending', 'quiesce', ?2, ?2, NULL, '{}'
                 )",
                rusqlite::params![del_agent, now_str],
            )?;
            Ok(())
        })?;

        checkpoint.release.notify_one();

        tokio::time::timeout(Duration::from_secs(10), turn_task).await???;
        assert_eq!(
            provider.call_count(),
            0,
            "provider.complete_turn must NOT be called when agent enters deletion before send"
        );
        let settled = del_runtime
            .runtime_db()
            .queue_entries()
            .latest(&accepted.id)?
            .context("expected queue entry for turn 701")?;
        assert_eq!(settled.status, QueueEntryStatus::Aborted);
        assert!(del_runtime.agent_state().await?.current_run_id.is_none());

        let err = del_runtime
            .prepare_loaded_context_prompt(&accepted, None, None, "turn-after-deleting", None)
            .await
            .expect_err("deleting agent must fail Execution prompt capture closed");
        assert!(
            err.downcast_ref::<PreviewAgentDeletingOrRetiredError>()
                .is_some(),
            "expected PreviewAgentDeletingOrRetiredError, got: {err:#}"
        );
        db.transaction(|tx| {
            tx.execute(
                "DELETE FROM agent_deletion_jobs WHERE deletion_id = 'del-job-stage6'",
                [],
            )?;
            Ok(())
        })?;
        drop(run_loop);
        host.shutdown().await?;
    }

    Ok(())
}

#[tokio::test]
async fn long_history_2000_turn_stage6_execution_cut_meets_o1_watermark_page_read_and_rfc_latency_budgets(
) -> Result<()> {
    let (_home, host, runtime, _provider) = stage6_host(["STAGE6_LONG_HISTORY_REPLY"]).await?;
    let agent_id = runtime.agent_id().await?;
    let run_loop = runtime.pause_run_loop_for_monitor_test().await;
    let refresh = runtime.hold_resource_refresh_for_test().await?;
    strip_resident_input_evidence(&runtime).await?;

    let scope = runtime.inner.resources.scope.clone();
    let db = host.runtime_db();

    // Seed 2,050 historical completed turns + 32 large (~128 KiB each = ~4 MiB)
    // `ToolExecution` rows in one bulk transaction so `turn_records` has 2,050+
    // heap pages and `tool_executions` exercises `v160` header covering reads.
    let scope_for_seed = scope.clone();
    let agent_id_for_seed = agent_id.clone();
    db.transaction(|tx| {
        let large_blob = "X".repeat(128 * 1024);
        let mut records_to_register = Vec::with_capacity(2050 * 2 + 32);
        for idx in 1..=2050u64 {
            let turn_id = format!("turn:stage6:bulk:{idx:04}");
            let msg_id = format!("msg:stage6:bulk:{idx:04}");
            let mut msg = MessageEnvelope::new(
                &agent_id_for_seed,
                MessageKind::OperatorPrompt,
                MessageOrigin::Operator {
                    actor_id: Some("bulk-op".into()),
                    actor_display_name: None,
                },
                AuthorityClass::OperatorInstruction,
                Priority::Normal,
                MessageBody::Text {
                    text: format!("BULK_USER_TURN_{idx:04}"),
                },
            );
            msg.id = msg_id.clone();
            msg.turn_id = Some(turn_id.clone());
            msg.message_seq = Some(idx);
            crate::runtime_db::evidence::upsert_message_tx(tx, &msg)?;

            let mut turn = TurnRecord::new(&agent_id_for_seed, &turn_id, idx);
            turn.input_message_ids = vec![msg_id.clone()];
            turn.terminal = Some(TurnTerminalSummary {
                kind: TurnTerminalKind::Completed,
                reason: None,
                no_brief_reason: None,
                completed_at: Utc::now(),
                duration_ms: 5,
            });

            if idx > 2018 {
                let mut tr = TranscriptEntry::new(
                    &agent_id_for_seed,
                    TranscriptEntryKind::AssistantRound,
                    Some(1),
                    Some(msg_id.clone()),
                    serde_json::json!({
                        "turn_id": turn_id,
                        "blocks": [{
                            "type": "text",
                            "text": format!("BULK_ASSISTANT_REPLY_{idx:04}"),
                        }],
                    }),
                );
                tr.id = format!("tr:stage6:bulk:{idx:04}");
                let (saved_tr, _) =
                    crate::runtime_db::evidence::append_transcript_entry_tx(tx, &tr)?;
                records_to_register.push(
                    crate::runtime_db::input_evidence_snapshot::CanonicalInputEvidence::Transcript(
                        saved_tr,
                    ),
                );

                let now = Utc::now();
                let tool = ToolExecutionRecord {
                    id: format!("tool:stage6:bulk:{idx:04}"),
                    agent_id: agent_id_for_seed.clone(),
                    work_item_id: None,
                    turn_index: idx,
                    turn_id: Some(turn_id.clone()),
                    tool_name: "read_file".into(),
                    created_at: now,
                    completed_at: Some(now),
                    duration_ms: 4,
                    authority_class: AuthorityClass::OperatorInstruction,
                    status: ToolExecutionStatus::Success,
                    input: serde_json::json!({"path": format!("/tmp/file_{idx}.txt")}),
                    output: serde_json::json!({"content": large_blob}),
                    summary: format!("read /tmp/file_{idx}.txt"),
                    call_binding: None,
                    invocation_surface: None,
                };
                crate::runtime_db::evidence::insert_tool_evidence_tx(tx, &tool)?;
                turn.tool_execution_ids.push(tool.id.clone());
                records_to_register.push(
                    crate::runtime_db::input_evidence_snapshot::CanonicalInputEvidence::ToolExecution(
                        tool,
                    ),
                );
            }

            crate::runtime_db::repositories::upsert_turn_record_tx(tx, &turn)?;
            records_to_register.push(
                crate::runtime_db::input_evidence_snapshot::CanonicalInputEvidence::Message(msg),
            );
            records_to_register.push(
                crate::runtime_db::input_evidence_snapshot::CanonicalInputEvidence::Turn(turn),
            );
        }
        crate::runtime_db::input_evidence_snapshot::register_committed_input_evidence_tx(
            tx,
            &scope_for_seed,
            &records_to_register,
        )?;
        tx.execute(
            "UPDATE agent_states
                SET payload_json = json_set(payload_json, '$.turn_index', 2050)
              WHERE agent_id = ?1",
            [&agent_id_for_seed],
        )?;
        Ok(())
    })?;

    // Align published `AgentSnapshot.state.turn_index = 2050` while keeping
    // `AgentSnapshot.input_evidence == None`.
    {
        let mut owner = runtime.inner.mutation_owner.reserve().await?;
        let old = owner.capture_ready_snapshot()?.unwrap();
        let mut updated_state = (*old.state).clone();
        updated_state.turn_index = 2050;
        let updated_state = Arc::new(updated_state);
        owner.begin(crate::ids::audit_event_id())?;
        owner.committed_prepared_with_scheduling_domains(
            updated_state.clone(),
            old.episodes.clone(),
            None,
            old.work.clone(),
            old.tasks.clone(),
            old.scheduling.clone(),
        )?;
        let published = owner.publish(updated_state)?;
        assert!(published.scheduler_observer.is_none());
    }

    // 1. Prove `PreviewDeletionFence::observe_tx` (`deleted_turn_watermark_tx`) is
    //    strictly O(1) via `SQLITE_DBSTATUS_CACHE_HIT + SQLITE_DBSTATUS_CACHE_MISS`
    //    even with 2,050 rows in `turn_records` (<= 16 B-tree pages total vs
    //    2,050+ heap pages before the `runtime_sequences` watermark fix).
    let scope_for_fence = scope.clone();
    let fence_pages_touched = db.with_read(|conn| {
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Deferred)?;
        // Prime sqlite_master schema cache on this reader connection first.
        let _ = PreviewDeletionFence::observe_tx(&tx, &scope_for_fence)?;
        unsafe {
            let mut hit_reset = 0i32;
            let mut miss_reset = 0i32;
            let mut highwater = 0i32;
            rusqlite::ffi::sqlite3_db_status(
                tx.handle(),
                rusqlite::ffi::SQLITE_DBSTATUS_CACHE_HIT,
                &mut hit_reset,
                &mut highwater,
                1,
            );
            rusqlite::ffi::sqlite3_db_status(
                tx.handle(),
                rusqlite::ffi::SQLITE_DBSTATUS_CACHE_MISS,
                &mut miss_reset,
                &mut highwater,
                1,
            );
        }
        let _fence = PreviewDeletionFence::observe_tx(&tx, &scope_for_fence)?;
        let total_pages = unsafe {
            let mut hits = 0i32;
            let mut misses = 0i32;
            let mut highwater = 0i32;
            rusqlite::ffi::sqlite3_db_status(
                tx.handle(),
                rusqlite::ffi::SQLITE_DBSTATUS_CACHE_HIT,
                &mut hits,
                &mut highwater,
                0,
            );
            rusqlite::ffi::sqlite3_db_status(
                tx.handle(),
                rusqlite::ffi::SQLITE_DBSTATUS_CACHE_MISS,
                &mut misses,
                &mut highwater,
                0,
            );
            (hits + misses) as usize
        };
        tx.commit()?;
        Ok(total_pages)
    })?;
    assert!(
        fence_pages_touched <= 20,
        "expected O(1) PreviewDeletionFence::observe_tx B-tree page reads (<= 20) across 2,050 turns, got {fence_pages_touched}"
    );

    // 2. Claim & start turn #2051 and verify RFC Stage 6 warm Execution cut
    //    hold-time budgets (`p95 <= 10 ms`, `p99 <= 50 ms`) and zero cache misses.
    let accepted = runtime
        .enqueue(MessageEnvelope::new(
            &agent_id,
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: Some("stage6-bench".into()),
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: "STAGE6_BENCHMARK_TURN_2051".into(),
            },
        ))
        .await?;
    let RunLoopPoll::Message(scheduled) = SchedulerDecisionExecutor::new(&runtime).poll().await?
    else {
        anyhow::bail!("scheduler did not claim turn #2051");
    };
    assert_eq!(scheduled.message.id, accepted.id);
    let continuation = scheduled.dispatch_plan.continuation_resolution.as_ref();
    let (turn_id, _) = runtime
        .begin_dispatch_turn(
            &scheduled.message,
            None,
            None,
            scheduled
                .dispatch_plan
                .execution_admission_provenance
                .clone(),
            &scheduled.dispatch_plan.prior_closure,
        )
        .await?;

    // Warm once so `VersionedEvidenceCache` holds the selected window entries.
    let warmed = runtime
        .prepare_loaded_context_prompt(&scheduled.message, continuation, None, &turn_id, None)
        .await?;
    assert!(warmed.render_dump().contains("BULK_USER_TURN_2050"));
    assert!(warmed.render_dump().contains("BULK_ASSISTANT_REPLY_2050"));

    let held_owner = runtime.inner.mutation_owner.reserve().await?;
    let held_root = held_owner.capture_ready_snapshot()?.unwrap();
    let misses_before = db.evidence_cache().stats().misses;
    let ordinary_before = db.reader_pool_stats_for_tests().checkout_attempts;
    let config = context_config();
    let history_policy = turn::context_history_preparation(
        &agent_id,
        &ModelRouteRef::parse_compatible("openai/gpt-5.4").unwrap(),
    );

    // Measure both the pure `DEFERRED` transaction hold time (`read_for_preparation`
    // + `CachedScopedEvidenceReader` + `acquire_scoped_context_records`, RFC budget:
    // `p95 <= 10 ms`, `p99 <= 50 ms`) and full end-to-end `capture_ready_turn_context`.
    let mut tx_hold_samples_us = Vec::with_capacity(40);
    let mut full_capture_samples_us = Vec::with_capacity(40);
    for _ in 0..40 {
        let state_for_cut = held_root.state.clone();
        let scope_for_cut = scope.clone();
        let msg_for_cut = scheduled.message.clone();
        let cont_for_cut = continuation.cloned();
        let cfg_for_cut = config.clone();
        let tx_us = db.read_for_preparation_labelled("context.stage6_bench", |tx| {
            let t_tx = Instant::now();
            let _fence = PreviewDeletionFence::observe_tx(tx, &scope_for_cut)?;
            let scope_read = ContextDurableRead::new(tx, &scope_for_cut.agent_id).scope_read()?;
            let control_rev = scope_read
                .facts()
                .control_revision
                .context("expected control_revision")?;
            let reader = CachedScopedEvidenceReader::new(
                tx,
                scope_for_cut.clone(),
                &scope_read,
                crate::runtime::versioned_domain::ScopeLiveness::ActiveOnly,
                Some(control_rev),
            )?;
            validate_context_execution(&reader, &state_for_cut, &msg_for_cut)?;
            let _records = acquire_scoped_context_records(
                &reader,
                state_for_cut,
                &msg_for_cut,
                cont_for_cut.as_ref(),
                &cfg_for_cut,
                history_policy,
                Vec::new(),
                crate::context::ContextAcquisitionReport::default(),
                None,
                None,
            )?;
            Ok(t_tx.elapsed().as_micros() as u64)
        })?;
        tx_hold_samples_us.push(tx_us);

        let t0 = Instant::now();
        let _captured = runtime
            .capture_ready_turn_context(&scheduled.message, continuation, None, None, None)
            .await?;
        full_capture_samples_us.push(t0.elapsed().as_micros() as u64);
    }
    drop(held_owner);
    assert_eq!(
        db.evidence_cache().stats().misses,
        misses_before,
        "40 warm Ready Execution captures must incur 0 VersionedEvidenceCache misses"
    );
    assert_eq!(
        db.reader_pool_stats_for_tests().checkout_attempts,
        ordinary_before,
        "Execution capture must never touch ordinary readers"
    );
    tx_hold_samples_us.sort_unstable();
    full_capture_samples_us.sort_unstable();
    let tx_p95_ms = tx_hold_samples_us
        [(tx_hold_samples_us.len() * 95 / 100).min(tx_hold_samples_us.len() - 1)]
        as f64
        / 1000.0;
    let tx_p99_ms = tx_hold_samples_us[tx_hold_samples_us.len() - 1] as f64 / 1000.0;
    let full_p95_ms = full_capture_samples_us
        [(full_capture_samples_us.len() * 95 / 100).min(full_capture_samples_us.len() - 1)]
        as f64
        / 1000.0;
    let full_p99_ms = full_capture_samples_us[full_capture_samples_us.len() - 1] as f64 / 1000.0;
    let full_p95_budget_ms = if cfg!(debug_assertions) { 25.0 } else { 10.0 };
    assert!(
        tx_p95_ms <= 10.0 && tx_p99_ms <= 50.0,
        "warm Stage 6 DEFERRED transaction hold time exceeded RFC budget on 2,050-turn history: tx_p95={tx_p95_ms:.2}ms (budget <= 10ms), tx_p99={tx_p99_ms:.2}ms (budget <= 50ms)"
    );
    assert!(
        full_p95_ms <= full_p95_budget_ms && full_p99_ms <= 50.0,
        "warm Stage 6 full Ready Execution capture exceeded budget on 2,050-turn history: full_p95={full_p95_ms:.2}ms (budget <= {full_p95_budget_ms:.1}ms), full_p99={full_p99_ms:.2}ms (budget <= 50ms)"
    );

    drop((refresh, scheduled, run_loop));
    host.shutdown().await?;
    Ok(())
}

async fn stage6_http_loopback_host() -> Result<(
    tempfile::TempDir,
    RuntimeHost,
    RuntimeHandle,
    Arc<AtomicUsize>,
    Arc<std::sync::atomic::AtomicBool>,
    tokio::task::JoinHandle<()>,
)> {
    use axum::{
        http::{header, StatusCode},
        response::IntoResponse,
        routing::post,
        Json, Router,
    };

    let http_hits = Arc::new(AtomicUsize::new(0));
    let rate_limit_once = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let hits_for_srv = Arc::clone(&http_hits);
    let rate_limit_for_srv = Arc::clone(&rate_limit_once);
    let app = Router::new().route(
        "/v1/chat/completions",
        post(move |Json(_body): Json<serde_json::Value>| {
            let hits = Arc::clone(&hits_for_srv);
            let rate_limit = Arc::clone(&rate_limit_for_srv);
            async move {
                let call_no = hits.fetch_add(1, Ordering::SeqCst) + 1;
                if rate_limit.swap(false, Ordering::SeqCst) {
                    return (
                        StatusCode::TOO_MANY_REQUESTS,
                        [(header::RETRY_AFTER, "0")],
                        Json(serde_json::json!({
                            "error": {
                                "message": "rate limit simulated for retry window test",
                                "type": "rate_limit_error"
                            }
                        })),
                    )
                        .into_response();
                }
                Json(serde_json::json!({
                    "id": format!("stage6-http-{call_no}"),
                    "object": "chat.completion",
                    "created": 1,
                    "model": "stage6-loopback-model",
                    "choices": [{
                        "index": 0,
                        "message": {
                            "role": "assistant",
                            "content": format!("STAGE6_HTTP_REPLY_{call_no}")
                        },
                        "finish_reason": "stop"
                    }],
                    "usage": {"prompt_tokens": 12, "completion_tokens": 4, "total_tokens": 16}
                }))
                .into_response()
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let home = tempfile::tempdir()?;
    std::fs::write(
        home.path().join("config.json"),
        serde_json::to_vec(&serde_json::json!({
            "model": {"default": "openai/gpt-5.4"},
            "runtime": {"disable_provider_fallback": true},
            "providers": {
                "openai": {
                    "transport": "openai_chat_completions",
                    "base_url": format!("http://{addr}/v1"),
                    "auth": {"source": "none", "kind": "none"}
                }
            }
        }))?,
    )?;
    let mut config = crate::config::AppConfig::load_with_home(Some(home.path().to_path_buf()))?;
    config.user_home_dir = None;
    config.fallback_models.clear();
    if let Some(endpoint) = config
        .providers
        .get_mut(&crate::config::ProviderId::openai())
    {
        endpoint.credential = None;
        endpoint.auth.kind = crate::config::CredentialKind::None;
        endpoint.auth.source = crate::config::CredentialSource::None;
        endpoint.transport = crate::config::ProviderTransportKind::OpenAiChatCompletions;
    }
    let host = RuntimeHost::new(config)?;
    let runtime = host.default_runtime().await?;
    runtime.wait_for_bootstrap().await?;
    runtime.await_initial_resources().await;
    Ok((home, host, runtime, http_hits, rate_limit_once, server))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn transport_dispatch_guard_blocks_http_send_and_retries_after_outer_check_passes(
) -> Result<()> {
    // Subcase 1 (`admission == None`): outer pre-check in
    // `complete_turn_with_cooling_recovery_inner` passes (`Valid`), then inside
    // `transports/http.rs` (`PromptDeletionDispatchGuard::before_dispatch`) a
    // concurrent turn-content deletion commits before `client.execute`.
    // Zero HTTP requests may be transmitted (`http_hits` unchanged) and no
    // retry may fire with invalidated prompt content.
    {
        let (_home, host, runtime, http_hits, _rate_limit_once, server) =
            stage6_http_loopback_host().await?;
        let agent_id = runtime.agent_id().await?;
        let _turn0_id =
            run_operator_turn(&runtime, &agent_id, "STAGE6_TRANSPORT_HISTORY_0").await?;
        let turn1_id = run_operator_turn(&runtime, &agent_id, "STAGE6_TRANSPORT_HISTORY_1").await?;
        let hits_before = http_hits.load(Ordering::SeqCst);
        assert_eq!(hits_before, 2);

        let run_loop = runtime.pause_run_loop_for_monitor_test().await;
        let db = host.runtime_db();
        let outer_checkpoint = Arc::clone(db.provider_before_send_checkpoint_for_tests());
        outer_checkpoint.armed.store(true, Ordering::SeqCst);

        let (hook_reached_tx, mut hook_reached_rx) = tokio::sync::mpsc::unbounded_channel();
        let (hook_release_tx, hook_release_rx) = std::sync::mpsc::channel::<()>();
        let hook_release_rx = Mutex::new(Some(hook_release_rx));
        db.set_transport_before_dispatch_hook_for_tests(move |call_index| {
            let _ = hook_reached_tx.send(call_index);
            if call_index == 0 {
                if let Some(rx) = hook_release_rx.lock().unwrap().take() {
                    rx.recv().expect("release transport before_dispatch hook");
                }
            }
        });

        let accepted = runtime
            .enqueue(MessageEnvelope::new(
                &agent_id,
                MessageKind::OperatorPrompt,
                MessageOrigin::Operator {
                    actor_id: Some("stage6-transport-no-admission".into()),
                    actor_display_name: None,
                },
                AuthorityClass::OperatorInstruction,
                Priority::Normal,
                MessageBody::Text {
                    text: "STAGE6_TRANSPORT_POST_OUTER_CHECK_1".into(),
                },
            ))
            .await?;
        let RunLoopPoll::Message(mut scheduled) =
            SchedulerDecisionExecutor::new(&runtime).poll().await?
        else {
            anyhow::bail!("scheduler did not claim post-outer-check turn");
        };
        assert_eq!(scheduled.message.id, accepted.id);
        // Exercise the `admission == None` path on the real HTTP transport.
        scheduled.dispatch_plan.provider_admission = None;
        let turn_task = tokio::spawn(execute_claimed_turn_to_settlement(
            runtime.clone(),
            scheduled,
        ));

        // 1) Let the outer checkpoint reach and release BEFORE any deletion so
        //    the outer `verify_prompt_deletion_fence_for_dispatch` check passes!
        tokio::time::timeout(Duration::from_secs(5), outer_checkpoint.reached.notified()).await?;
        outer_checkpoint.release.notify_one();

        // 2) Wait until `transports/http.rs` enters `guard.before_dispatch()`
        //    after `FallbackProvider` and `RequestBuilder::build_split()`.
        let call_index = tokio::time::timeout(Duration::from_secs(5), hook_reached_rx.recv())
            .await?
            .context("transport before_dispatch hook did not fire")?;
        assert_eq!(call_index, 0);
        assert_eq!(
            http_hits.load(Ordering::SeqCst),
            hits_before,
            "HTTP request must not be transmitted before PromptDeletionDispatchGuard::before_dispatch completes"
        );

        // 3) Commit turn-content deletion watermark advance after outer check passed.
        let agent_id_for_del = agent_id.clone();
        let turn1_for_del = turn1_id.clone();
        let deleted_at = holon_storage::codec::timestamp(Utc::now());
        db.transaction(|tx| {
            let _ = holon_storage::sequences::allocate_runtime_sequence_tx(
                tx,
                crate::runtime_db::cached_scoped_evidence_reader::TURN_CONTENT_DELETION_SEQUENCE_DOMAIN,
                &holon_storage::sequences::agent_sequence_scope(&agent_id_for_del),
            )?;
            tx.execute(
                "UPDATE turn_records SET content_deleted_at = ?3
                  WHERE agent_id = ?1 AND turn_id = ?2",
                rusqlite::params![agent_id_for_del, turn1_for_del, deleted_at],
            )?;
            Ok(())
        })?;

        hook_release_tx
            .send(())
            .expect("signal transport hook release");
        tokio::time::timeout(Duration::from_secs(10), turn_task).await???;
        db.clear_transport_before_dispatch_hook_for_tests();

        assert_eq!(
            http_hits.load(Ordering::SeqCst),
            hits_before,
            "zero HTTP requests may be sent when deletion commits before transport guard"
        );
        assert_eq!(
            db.transport_before_dispatch_calls_for_tests(),
            1,
            "deletion rejection in transport guard must not retry stale prompt content"
        );
        let settled = db
            .queue_entries()
            .latest(&accepted.id)?
            .context("expected queue entry")?;
        assert_eq!(settled.status, QueueEntryStatus::Aborted);
        drop(run_loop);
        host.shutdown().await?;
        server.abort();
    }

    // Subcase 2 (`admission == None`, multi-attempt quota/retry window inside
    // one `FallbackProvider::complete_turn_with_diagnostics` call):
    // Attempt 1 passes `before_dispatch` and receives HTTP 429 (`Retry-After: 0`),
    // causing `FallbackProvider` to acquire `ProviderQuotaCoordinator` and loop
    // to Attempt 2 without returning to the outer check. Deletion commits right
    // before Attempt 2's `before_dispatch`; Attempt 2 must NOT be sent (`+1`
    // total HTTP hit, never `+2`) and must abort without further retries.
    {
        let (_home, host, runtime, http_hits, rate_limit_once, server) =
            stage6_http_loopback_host().await?;
        let agent_id = runtime.agent_id().await?;
        let _turn0_id = run_operator_turn(&runtime, &agent_id, "STAGE6_RETRY_HISTORY_0").await?;
        let hits_before = http_hits.load(Ordering::SeqCst);
        assert_eq!(hits_before, 1);

        let run_loop = runtime.pause_run_loop_for_monitor_test().await;
        let db = host.runtime_db();
        rate_limit_once.store(true, Ordering::SeqCst);

        let (hook_reached_tx, mut hook_reached_rx) = tokio::sync::mpsc::unbounded_channel();
        let (hook_release_tx, hook_release_rx) = std::sync::mpsc::channel::<()>();
        let hook_release_rx = Mutex::new(Some(hook_release_rx));
        db.set_transport_before_dispatch_hook_for_tests(move |call_index| {
            let _ = hook_reached_tx.send(call_index);
            if call_index == 1 {
                if let Some(rx) = hook_release_rx.lock().unwrap().take() {
                    rx.recv()
                        .expect("release attempt-2 transport before_dispatch hook");
                }
            }
        });

        let accepted = runtime
            .enqueue(MessageEnvelope::new(
                &agent_id,
                MessageKind::OperatorPrompt,
                MessageOrigin::Operator {
                    actor_id: Some("stage6-transport-retry-window".into()),
                    actor_display_name: None,
                },
                AuthorityClass::OperatorInstruction,
                Priority::Normal,
                MessageBody::Text {
                    text: "STAGE6_TRANSPORT_RETRY_WINDOW_2".into(),
                },
            ))
            .await?;
        let RunLoopPoll::Message(mut scheduled) =
            SchedulerDecisionExecutor::new(&runtime).poll().await?
        else {
            anyhow::bail!("scheduler did not claim retry-window turn");
        };
        scheduled.dispatch_plan.provider_admission = None;
        let turn_task = tokio::spawn(execute_claimed_turn_to_settlement(
            runtime.clone(),
            scheduled,
        ));

        let first_attempt = tokio::time::timeout(Duration::from_secs(5), hook_reached_rx.recv())
            .await?
            .context("attempt 1 hook missing")?;
        assert_eq!(first_attempt, 0);
        let second_attempt = tokio::time::timeout(Duration::from_secs(5), hook_reached_rx.recv())
            .await?
            .context("attempt 2 hook missing after HTTP 429 quota wait")?;
        assert_eq!(second_attempt, 1);
        assert_eq!(
            http_hits.load(Ordering::SeqCst),
            hits_before + 1,
            "attempt 1 hit HTTP 429, attempt 2 is paused before send"
        );

        let incarnation = i64::try_from(runtime.inner.identity_incarnation)?;
        let agent_id_for_prune = agent_id.clone();
        db.transaction(|tx| {
            tx.execute(
                "INSERT INTO input_evidence_prune_tombstones
                   (agent_id, identity_incarnation, family, record_id, prune_revision)
                 VALUES (?1, ?2, 'brief', 'pruned-between-attempts', 1)",
                rusqlite::params![agent_id_for_prune, incarnation],
            )?;
            Ok(())
        })?;

        hook_release_tx
            .send(())
            .expect("signal attempt 2 hook release");
        tokio::time::timeout(Duration::from_secs(10), turn_task).await???;
        db.clear_transport_before_dispatch_hook_for_tests();

        assert_eq!(
            http_hits.load(Ordering::SeqCst),
            hits_before + 1,
            "attempt 2 must NOT be sent over HTTP after prune tombstone commit"
        );
        assert_eq!(
            db.transport_before_dispatch_calls_for_tests(),
            2,
            "rejection on attempt 2 must terminate without attempt 3"
        );
        let settled = db
            .queue_entries()
            .latest(&accepted.id)?
            .context("expected queue entry")?;
        assert_eq!(settled.status, QueueEntryStatus::Aborted);
        drop(run_loop);
        host.shutdown().await?;
        server.abort();
    }

    // Subcase 3 (`admission == Some(ProviderTurnAdmission)`): preserves
    // `ProviderAdmission` composition while checking `deletion_fence` BEFORE
    // charging an admission dispatch lease when deletion commits after the
    // outer check passes.
    {
        let (_home, host, runtime, http_hits, _rate_limit_once, server) =
            stage6_http_loopback_host().await?;
        let agent_id = runtime.agent_id().await?;
        let turn0_id = run_operator_turn(&runtime, &agent_id, "STAGE6_ADMISSION_HISTORY_0").await?;
        let hits_before = http_hits.load(Ordering::SeqCst);
        assert_eq!(hits_before, 1);

        let run_loop = runtime.pause_run_loop_for_monitor_test().await;
        let db = host.runtime_db();
        let outer_checkpoint = Arc::clone(db.provider_before_send_checkpoint_for_tests());
        outer_checkpoint.armed.store(true, Ordering::SeqCst);

        let (hook_reached_tx, mut hook_reached_rx) = tokio::sync::mpsc::unbounded_channel();
        let (hook_release_tx, hook_release_rx) = std::sync::mpsc::channel::<()>();
        let hook_release_rx = Mutex::new(Some(hook_release_rx));
        db.set_transport_before_dispatch_hook_for_tests(move |call_index| {
            let _ = hook_reached_tx.send(call_index);
            if call_index == 0 {
                if let Some(rx) = hook_release_rx.lock().unwrap().take() {
                    rx.recv().expect("release admission transport hook");
                }
            }
        });

        let accepted = runtime
            .enqueue(MessageEnvelope::new(
                &agent_id,
                MessageKind::OperatorPrompt,
                MessageOrigin::Operator {
                    actor_id: Some("stage6-transport-with-admission".into()),
                    actor_display_name: None,
                },
                AuthorityClass::OperatorInstruction,
                Priority::Normal,
                MessageBody::Text {
                    text: "STAGE6_TRANSPORT_WITH_ADMISSION_1".into(),
                },
            ))
            .await?;
        let RunLoopPoll::Message(scheduled) =
            SchedulerDecisionExecutor::new(&runtime).poll().await?
        else {
            anyhow::bail!("scheduler did not claim admission turn");
        };
        assert!(
            scheduled.dispatch_plan.provider_admission.is_some(),
            "expected active ProviderTurnAdmission on configured HTTP host"
        );
        let requests_before: i64 = db.with_read(|conn| {
            Ok(conn.query_row(
                "SELECT COUNT(*) FROM provider_recovery_requests",
                [],
                |row| row.get(0),
            )?)
        })?;

        let turn_task = tokio::spawn(execute_claimed_turn_to_settlement(
            runtime.clone(),
            scheduled,
        ));

        tokio::time::timeout(Duration::from_secs(5), outer_checkpoint.reached.notified()).await?;
        outer_checkpoint.release.notify_one();

        let call_index = tokio::time::timeout(Duration::from_secs(5), hook_reached_rx.recv())
            .await?
            .context("admission transport before_dispatch hook did not fire")?;
        assert_eq!(call_index, 0);
        assert_eq!(http_hits.load(Ordering::SeqCst), hits_before);

        let agent_id_for_del = agent_id.clone();
        let turn0_for_del = turn0_id.clone();
        let deleted_at = holon_storage::codec::timestamp(Utc::now());
        db.transaction(|tx| {
            let _ = holon_storage::sequences::allocate_runtime_sequence_tx(
                tx,
                crate::runtime_db::cached_scoped_evidence_reader::TURN_CONTENT_DELETION_SEQUENCE_DOMAIN,
                &holon_storage::sequences::agent_sequence_scope(&agent_id_for_del),
            )?;
            tx.execute(
                "UPDATE turn_records SET content_deleted_at = ?3
                  WHERE agent_id = ?1 AND turn_id = ?2",
                rusqlite::params![agent_id_for_del, turn0_for_del, deleted_at],
            )?;
            Ok(())
        })?;

        hook_release_tx
            .send(())
            .expect("signal admission transport hook release");
        tokio::time::timeout(Duration::from_secs(10), turn_task).await???;
        db.clear_transport_before_dispatch_hook_for_tests();

        assert_eq!(
            http_hits.load(Ordering::SeqCst),
            hits_before,
            "zero HTTP requests may be sent when deletion commits before admission+deletion transport guard"
        );
        let requests_after: i64 = db.with_read(|conn| {
            Ok(conn.query_row(
                "SELECT COUNT(*) FROM provider_recovery_requests",
                [],
                |row| row.get(0),
            )?)
        })?;
        assert_eq!(
            requests_after, requests_before,
            "PromptDeletionDispatchGuard must reject before charging a ProviderAdmission dispatch lease"
        );
        let settled = db
            .queue_entries()
            .latest(&accepted.id)?
            .context("expected queue entry")?;
        assert_eq!(settled.status, QueueEntryStatus::Aborted);
        drop(run_loop);
        host.shutdown().await?;
        server.abort();
    }

    Ok(())
}

#[tokio::test]
async fn stage7_retired_resident_input_evidence_preserves_bounded_observers_prune_eviction_and_4976_eager_startup_validation(
) -> Result<()> {
    use crate::runtime_db::{
        input_evidence_snapshot::ConstructorQuarantineSource, retention::RuntimeDbRetentionPolicy,
    };
    use crate::types::{BriefKind, BriefRecord};

    let (_home, host, runtime, _provider) =
        stage6_host(["STAGE7_REPLY_ONE", "STAGE7_REPLY_TWO"]).await?;
    let agent_id = runtime.agent_id().await?;
    let _turn1 = run_operator_turn(&runtime, &agent_id, "STAGE7_USER_ONE").await?;
    let turn2 = run_operator_turn(&runtime, &agent_id, "STAGE7_USER_TWO").await?;

    // 1. Emit `SCHEDULER_BRIEF_LIMIT + 5` briefs through the owned external
    //    evidence commit path and verify `AgentSnapshot.scheduler_observer` stays
    //    strictly capped at the newest `SCHEDULER_BRIEF_LIMIT` chronological briefs.
    let cap = crate::runtime::scheduler::SCHEDULER_BRIEF_LIMIT;
    let base_time = Utc::now() + chrono::Duration::seconds(1);
    let mut emitted_ids = Vec::new();
    for idx in 0..(cap + 5) {
        let mut brief = BriefRecord::new(
            &agent_id,
            BriefKind::Result,
            format!("stage7-brief-{idx:02}"),
            None,
            None,
        );
        brief.id = format!("brief:stage7-{idx:02}");
        brief.created_at = base_time + chrono::Duration::seconds(idx as i64);
        emitted_ids.push(brief.id.clone());
        runtime.persist_brief(&brief).await?;
    }

    let root = runtime
        .inner
        .mutation_owner
        .capture()?
        .context("expected ready AgentSnapshot")?;
    let observer = root
        .scheduler_observer
        .as_ref()
        .context("expected ready SchedulerObserverFacts")?;
    assert_eq!(
        observer.recent_briefs.len(),
        cap,
        "SchedulerObserverFacts must cap recent_briefs to SCHEDULER_BRIEF_LIMIT"
    );
    let retained_ids: Vec<String> = observer
        .recent_briefs
        .iter()
        .map(|brief| brief.id.clone())
        .collect();
    let total_briefs = retention_expected_tail_start(emitted_ids.len(), cap);
    assert_eq!(retained_ids.as_slice(), &emitted_ids[total_briefs..]);

    // 2. Verify `acquire_operator_state_read_projection_scoped` and
    //    `child_summary_from_root` execute with ZERO thread-local SQLite reader
    //    checkouts and ZERO preparation/writer admissions even while `MutationOwner`
    //    is held, and `host.local_agent_summary` succeeds cleanly afterward.
    {
        let _refresh = runtime.hold_resource_refresh_for_test().await?;
        let db = runtime.runtime_db().clone();
        let prep_before = db.preparation_pool_stats_for_tests().checkout_attempts;
        let writer = db.reader_pool_writer_weak_for_tests().upgrade().unwrap();
        let writes_before = writer.write_channel_admissions_for_tests()?;

        let _held = runtime.inner.mutation_owner.reserve().await?;
        let runtime_clone = runtime.clone();
        let db_clone = db.clone();
        let root_clone = root.clone();
        let handle = tokio::runtime::Handle::current();
        let (proj, child_obs, denied_attempts) =
            tokio::task::spawn_blocking(move || -> Result<_> {
                let denied = crate::diagnostics::io_probe::DenyResourceReaders::new();
                let proj = runtime_clone
                    .acquire_operator_state_read_projection_scoped(10, 10, &db_clone, &handle)?;
                let child_obs = runtime_clone.child_summary_from_root(&root_clone, &db_clone)?;
                Ok((proj, child_obs, denied.attempts()))
            })
            .await??;
        assert_eq!(proj.agent.agent.id, agent_id);
        assert_eq!(child_obs.state.id, agent_id);
        assert_eq!(
            observer.observability_briefs().len(),
            16,
            "SchedulerObserverFacts exposes bounded top-16 observability briefs"
        );
        assert_eq!(
            denied_attempts, 0,
            "memory-only observers must not check out SQLite resource readers"
        );
        assert_eq!(
            db.preparation_pool_stats_for_tests().checkout_attempts,
            prep_before,
            "memory-only observers must not check out preparation SQLite readers"
        );
        assert_eq!(
            writer.write_channel_admissions_for_tests()?,
            writes_before,
            "memory-only observers must not admit SQLite writer jobs"
        );
    }
    let summary = host.local_agent_summary(&agent_id).await?;
    assert_eq!(summary.agent.id, agent_id);

    // 3. Seed an aged unreferenced transcript entry, warm it into
    //    `VersionedEvidenceCache`, run an online retention pass, and verify
    //    post-commit `VersionedEvidenceCache` explicit eviction.
    let scope = observer.scope.clone();
    let mut aged_entry = TranscriptEntry::new(
        &agent_id,
        TranscriptEntryKind::IncomingMessage,
        None,
        None,
        serde_json::json!({"text": "aged-stage7-retention-target"}),
    );
    aged_entry.id = "transcript:stage7-aged".into();
    aged_entry.created_at = Utc::now() - chrono::Duration::days(100);
    let mut fresh_entry = TranscriptEntry::new(
        &agent_id,
        TranscriptEntryKind::IncomingMessage,
        None,
        None,
        serde_json::json!({"text": "fresh-stage7-retention-floor"}),
    );
    fresh_entry.id = "transcript:stage7-fresh".into();
    host.runtime_db()
        .transcript_entries()
        .append_in_scope(&scope, &aged_entry)?;
    host.runtime_db()
        .transcript_entries()
        .append_in_scope(&scope, &fresh_entry)?;

    let aged_key = crate::runtime::resident_input_evidence::InputEvidenceKey::new(
        crate::runtime::resident_input_evidence::InputEvidenceFamily::Transcript,
        &aged_entry.id,
    );
    {
        let mutation = runtime.begin_mutation().await?;
        let warmed = mutation.capture_scoped_input_roots_read(
            "stage7.warm_cache",
            std::collections::BTreeSet::from([aged_key.clone()]),
            Default::default(),
            false,
            None,
            None,
        )?;
        assert!(warmed.lookup(&aged_key)?.is_some());
    }
    let evictions_before = host
        .runtime_db()
        .evidence_cache()
        .stats()
        .evictions_explicit;
    let report = host
        .run_scoped_retention_pass(
            RuntimeDbRetentionPolicy {
                enabled: true,
                transcript_entries_days: 1,
                transcript_entries_min_rows: 1,
                ..Default::default()
            },
            Utc::now(),
        )
        .await?;
    assert!(
        report.transcript_entries.deleted_rows >= 1,
        "expected online retention pass to prune aged transcript entries"
    );
    assert!(
        host.runtime_db()
            .evidence_cache()
            .stats()
            .evictions_explicit
            > evictions_before,
        "online retention pass must evict pruned keys from VersionedEvidenceCache"
    );

    // 4. Verify `#4976` eager bootstrap constructor validation is preserved:
    //    removing a turn's strictly referenced input message without a tombstone
    //    must eagerly fail startup with `StrictInputEvidenceReferenceMissing`.
    let turn2_msg_id: String = host.runtime_db().with_read(|conn| {
        let payload: String = conn.query_row(
            "SELECT payload_json FROM turn_records WHERE agent_id = ?1 AND turn_id = ?2",
            rusqlite::params![agent_id, turn2],
            |row| row.get(0),
        )?;
        let record: TurnRecord = serde_json::from_str(&payload)?;
        record
            .input_message_ids
            .into_iter()
            .next()
            .context("turn2 input_message_id")
    })?;
    let saved_cfg = host.config().as_ref().clone();
    host.shutdown().await?;
    drop(runtime);
    drop(host);

    {
        let db = crate::runtime_db::RuntimeDb::open_and_migrate(
            saved_cfg.runtime_db_path(),
            saved_cfg.runtime_db_lock_path(),
        )?;
        db.transaction(|tx| {
            tx.execute(
                "DELETE FROM conversation_input_assignments WHERE agent_id = ?1 AND message_id = ?2",
                rusqlite::params![agent_id, turn2_msg_id],
            )?;
            tx.execute(
                "DELETE FROM queue_entries WHERE agent_id = ?1 AND message_id = ?2",
                rusqlite::params![agent_id, turn2_msg_id],
            )?;
            tx.execute(
                "DELETE FROM messages WHERE agent_id = ?1 AND message_id = ?2",
                rusqlite::params![agent_id, turn2_msg_id],
            )?;
            Ok(())
        })?;
    }

    let lease =
        crate::runtime_db::RuntimeDbLock::try_lock(saved_cfg.runtime_db_maintenance_lock_path())?;
    let startup_err =
        RuntimeHost::prepare_runtime_storage_with_maintenance_lease(&saved_cfg, &lease)
            .expect_err("#4976 constructor must eagerly validate mandatory roots at startup");
    let quarantine = startup_err
        .downcast_ref::<crate::runtime::AgentRecoveryConstructorQuarantine>()
        .context("expected certified #4976 AgentRecoveryConstructorQuarantine on startup")?;
    assert_eq!(quarantine.agent_id, agent_id);
    assert_eq!(
        quarantine.kind,
        ConstructorQuarantineSource::StrictInputEvidenceReferenceMissing
    );
    Ok(())
}

fn retention_expected_tail_start(total: usize, limit: usize) -> usize {
    total.saturating_sub(limit)
}
