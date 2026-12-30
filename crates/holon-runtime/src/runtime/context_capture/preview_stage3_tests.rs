use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
use std::time::Duration;

use anyhow::{Context, Result};
use chrono::Utc;

use super::*;
use crate::{
    host::{PublicAgentError, RuntimeHost},
    provider::{AgentProvider, ProviderTurnRequest, ProviderTurnResponse},
    runtime::tests::support::StubProvider,
    runtime_db::{
        cached_scoped_evidence_reader::PreviewAgentDeletingOrRetiredError,
        turn_content_deletion::delete_turn_content,
    },
    types::{
        AuthorityClass, MessageBody, MessageEnvelope, MessageKind, MessageOrigin, Priority,
        QueueEntryRecord, QueueEntryStatus,
    },
};

struct SequenceStubProvider {
    replies: Vec<String>,
    cursor: AtomicUsize,
}

impl SequenceStubProvider {
    fn new(replies: impl IntoIterator<Item = &'static str>) -> Self {
        Self {
            replies: replies.into_iter().map(str::to_owned).collect(),
            cursor: AtomicUsize::new(0),
        }
    }
}

#[async_trait::async_trait]
impl AgentProvider for SequenceStubProvider {
    async fn complete_turn(&self, request: ProviderTurnRequest) -> Result<ProviderTurnResponse> {
        let index = self.cursor.fetch_add(1, Ordering::SeqCst);
        let reply = self
            .replies
            .get(index)
            .cloned()
            .unwrap_or_else(|| format!("reply-{index}"));
        StubProvider::new(&reply).complete_turn(request).await
    }

    fn configured_model_refs(&self) -> Vec<String> {
        vec!["openai/gpt-5.4".into()]
    }
}

async fn stage3_host(
    replies: impl IntoIterator<Item = &'static str>,
) -> Result<(tempfile::TempDir, RuntimeHost, RuntimeHandle)> {
    let home = tempfile::tempdir()?;
    std::fs::write(
        home.path().join("config.json"),
        r#"{"model":{"default":"openai/gpt-5.4"}}"#,
    )?;
    let mut config = crate::config::AppConfig::load_with_home(Some(home.path().to_path_buf()))?;
    config.user_home_dir = None;
    let host =
        RuntimeHost::new_with_provider(config, Arc::new(SequenceStubProvider::new(replies)))?;
    let runtime = host.default_runtime().await?;
    runtime.wait_for_bootstrap().await?;
    runtime.await_initial_resources().await;
    Ok((home, host, runtime))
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
                actor_id: Some("stage3-test".into()),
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
async fn loaded_and_cold_preview_succeed_without_resident_input_evidence_across_cold_and_warm_cache(
) -> Result<()> {
    let (_home, host, runtime) =
        stage3_host(["ASSISTANT_REPLY_ALPHA_101", "ASSISTANT_REPLY_BETA_202"]).await?;
    let agent_id = runtime.agent_id().await?;
    run_operator_turn(&runtime, &agent_id, "USER_PROMPT_ALPHA_101").await?;
    run_operator_turn(&runtime, &agent_id, "USER_PROMPT_BETA_202").await?;

    let _run_loop = runtime.pause_run_loop_for_monitor_test().await;
    let _refresh = runtime.hold_resource_refresh_for_test().await?;

    // Explicitly strip `AgentSnapshot.scheduler_observer` to `None` so both the
    // `Reserved` fallback path and the `Ready` fast path prove zero reliance
    // on closed-world resident input/observer state.
    {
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
    }

    let db = host.runtime_db();
    db.evidence_cache().evict_agent(&agent_id);
    let misses_before_cold = db.evidence_cache().stats().misses;

    // 1. First loaded Preview exercises `Reserved` scheduler-facts preparation
    //    on a cold `VersionedEvidenceCache` and MUST NOT populate `scheduler_observer`.
    let loaded_cold = runtime
        .preview_prompt(
            "STAGE3_PARITY_QUERY".into(),
            AuthorityClass::OperatorInstruction,
        )
        .await?;
    assert!(
        runtime
            .inner
            .mutation_owner
            .capture()?
            .unwrap()
            .scheduler_observer
            .is_none(),
        "Preview must never populate AgentSnapshot.scheduler_observer"
    );
    let after_cold_stats = db.evidence_cache().stats();
    assert!(
        after_cold_stats.misses > misses_before_cold,
        "cold Preview should populate VersionedEvidenceCache"
    );

    // 2. Second loaded Preview runs while `MutationOwner` is held, proving the
    //    `Ready` fast path hits `VersionedEvidenceCache` with zero new misses
    //    and zero `input_evidence`.
    let held_owner = runtime.inner.mutation_owner.reserve().await?;
    let hits_before_warm = after_cold_stats.hits;
    let misses_before_warm = after_cold_stats.misses;
    let loaded_warm = runtime
        .preview_prompt(
            "STAGE3_PARITY_QUERY".into(),
            AuthorityClass::OperatorInstruction,
        )
        .await?;
    drop(held_owner);
    let after_warm_stats = db.evidence_cache().stats();
    assert_eq!(
        after_warm_stats.misses, misses_before_warm,
        "warm Ready Preview should incur zero VersionedEvidenceCache body misses"
    );
    assert!(
        after_warm_stats.hits > hits_before_warm,
        "warm Ready Preview should hit VersionedEvidenceCache"
    );

    // 3. Cold host Preview (both warm and freshly evicted) matches history and
    //    system prompt sections from a single DEFERRED transaction.
    let host_warm = host
        .preview_agent_prompt(
            &agent_id,
            "STAGE3_PARITY_QUERY".into(),
            AuthorityClass::OperatorInstruction,
        )
        .await?;
    db.evidence_cache().evict_agent(&agent_id);
    let host_evicted = host
        .preview_agent_prompt(
            &agent_id,
            "STAGE3_PARITY_QUERY".into(),
            AuthorityClass::OperatorInstruction,
        )
        .await?;

    let strip_current_input = |attachment: &str| -> String {
        attachment
            .split_once("\n\n## current_input\n")
            .map(|(prefix, _)| prefix.to_owned())
            .unwrap_or_else(|| attachment.to_owned())
    };
    assert_eq!(
        loaded_cold.rendered_system_prompt,
        loaded_warm.rendered_system_prompt
    );
    assert_eq!(
        strip_current_input(&loaded_cold.rendered_context_attachment),
        strip_current_input(&loaded_warm.rendered_context_attachment)
    );
    assert_eq!(
        host_warm.rendered_system_prompt,
        host_evicted.rendered_system_prompt
    );
    assert_eq!(
        strip_current_input(&host_warm.rendered_context_attachment),
        strip_current_input(&host_evicted.rendered_context_attachment)
    );
    assert_eq!(
        loaded_cold
            .system_sections
            .iter()
            .filter(|section| section.name != "media_tool_defaults")
            .map(|section| (&section.name, &section.content))
            .collect::<Vec<_>>(),
        host_warm
            .system_sections
            .iter()
            .filter(|section| section.name != "media_tool_defaults")
            .map(|section| (&section.name, &section.content))
            .collect::<Vec<_>>(),
    );
    assert_eq!(
        loaded_cold
            .context_sections
            .iter()
            .find(|section| section.name == "recent_turns")
            .map(|section| &section.content),
        host_warm
            .context_sections
            .iter()
            .find(|section| section.name == "recent_turns")
            .map(|section| &section.content),
    );
    for prompt in [&loaded_cold, &loaded_warm, &host_warm, &host_evicted] {
        let dump = prompt.render_dump();
        for expected in [
            "USER_PROMPT_ALPHA_101",
            "ASSISTANT_REPLY_ALPHA_101",
            "USER_PROMPT_BETA_202",
            "ASSISTANT_REPLY_BETA_202",
            "STAGE3_PARITY_QUERY",
        ] {
            assert!(
                dump.contains(expected),
                "expected {expected:?} in preview dump"
            );
        }
    }

    drop((_refresh, _run_loop));
    host.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn unrelated_external_queue_append_neither_invalidates_loaded_preview_cut_nor_leaks_unclaimed_input(
) -> Result<()> {
    let (_home, host, runtime) = stage3_host(["COMMITTED_ASSISTANT_REPLY_771"]).await?;
    let agent_id = runtime.agent_id().await?;
    run_operator_turn(&runtime, &agent_id, "COMMITTED_TURN_HISTORY_771").await?;

    let _run_loop = runtime.pause_run_loop_for_monitor_test().await;
    let _refresh = runtime.hold_resource_refresh_for_test().await?;
    // Warm Ready Preview once before holding `MutationOwner`.
    runtime
        .preview_prompt(
            "warm ready preview".into(),
            AuthorityClass::OperatorInstruction,
        )
        .await?;

    // Append both an unclaimed trusted-operator queued message and an unclaimed
    // external-evidence queued message directly to SQLite outside `MutationOwner`
    // so canonical pending count advances (`0 -> 2`) while `root.state.pending`
    // remains `0`, exercising both history and `TrustedOperator` anchor_messages().
    let unclaimed_operator = MessageEnvelope::new(
        &agent_id,
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: Some("queued-op".into()),
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "UNCLAIMED_QUEUED_OPERATOR_991".into(),
        },
    );
    let unclaimed_external = MessageEnvelope::new(
        &agent_id,
        MessageKind::WebhookEvent,
        MessageOrigin::Webhook {
            source: "webhook".into(),
            event_type: Some("push".into()),
        },
        AuthorityClass::ExternalEvidence,
        Priority::Normal,
        MessageBody::Text {
            text: "UNCLAIMED_QUEUED_EXTERNAL_992".into(),
        },
    );
    for unclaimed in [&unclaimed_operator, &unclaimed_external] {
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

    // Hold `MutationOwner` so Loaded Preview MUST complete on the Ready fast
    // path without invalidating the cut or reserving the owner, across both
    // OperatorInstruction and ExternalEvidence (which queries `anchor_messages`).
    let held_owner = runtime.inner.mutation_owner.reserve().await?;
    let token_before = held_owner.capture_ready_snapshot()?.unwrap().token;
    let loaded_op = tokio::time::timeout(
        Duration::from_secs(3),
        runtime.preview_prompt(
            "INSPECT_AFTER_UNCLAIMED_APPEND".into(),
            AuthorityClass::OperatorInstruction,
        ),
    )
    .await??;
    let loaded_ext = tokio::time::timeout(
        Duration::from_secs(3),
        runtime.preview_prompt(
            "INSPECT_EXTERNAL_AFTER_UNCLAIMED_APPEND".into(),
            AuthorityClass::ExternalEvidence,
        ),
    )
    .await??;
    assert_eq!(
        held_owner.capture_ready_snapshot()?.unwrap().token,
        token_before
    );
    drop(held_owner);

    let cold_ext = host
        .preview_agent_prompt(
            &agent_id,
            "INSPECT_EXTERNAL_AFTER_UNCLAIMED_APPEND".into(),
            AuthorityClass::ExternalEvidence,
        )
        .await?;

    for prompt in [&loaded_op, &loaded_ext, &cold_ext] {
        let dump = prompt.render_dump();
        assert!(dump.contains("COMMITTED_TURN_HISTORY_771"));
        assert!(dump.contains("COMMITTED_ASSISTANT_REPLY_771"));
        assert!(
            !dump.contains("UNCLAIMED_QUEUED_OPERATOR_991")
                && !dump.contains("UNCLAIMED_QUEUED_EXTERNAL_992"),
            "unclaimed queued input must never leak into Preview anchors or history"
        );
    }

    drop((_refresh, _run_loop));
    host.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn loaded_and_cold_preview_discard_stale_output_when_delete_turn_content_commits_before_return(
) -> Result<()> {
    let (_home, host, runtime) = stage3_host([
        "SECRET_TURN_ONE_ASSISTANT_441",
        "SECRET_TURN_TWO_ASSISTANT_442",
        "RETAINED_TURN_THREE_ASSISTANT_443",
    ])
    .await?;
    let agent_id = runtime.agent_id().await?;
    let turn1_id = run_operator_turn(&runtime, &agent_id, "SECRET_TURN_ONE_USER_441").await?;
    let turn2_id = run_operator_turn(&runtime, &agent_id, "SECRET_TURN_TWO_USER_442").await?;
    let _turn3_id = run_operator_turn(&runtime, &agent_id, "RETAINED_TURN_THREE_USER_443").await?;

    let _run_loop = runtime.pause_run_loop_for_monitor_test().await;
    let _refresh = runtime.hold_resource_refresh_for_test().await?;
    let db = host.runtime_db();
    let checkpoint = db.preview_before_return_checkpoint_for_tests().clone();

    // 1. Race `delete_turn_content(turn1)` against Loaded `runtime.preview_prompt`
    //    after its `DEFERRED` read committed and rendered the pre-deletion prompt.
    checkpoint.armed.store(true, Ordering::SeqCst);
    let loaded_task = tokio::spawn({
        let runtime = runtime.clone();
        async move {
            runtime
                .preview_prompt(
                    "CHECK_LOADED_REDACTION_FENCE".into(),
                    AuthorityClass::OperatorInstruction,
                )
                .await
        }
    });
    tokio::time::timeout(Duration::from_secs(5), checkpoint.reached.notified()).await?;
    delete_turn_content(db, &agent_id, &turn1_id, None, Utc::now())?
        .expect("turn 1 deletion succeeds");
    checkpoint.release.notify_one();

    let loaded_prompt = tokio::time::timeout(Duration::from_secs(5), loaded_task).await???;
    let loaded_dump = loaded_prompt.render_dump();
    assert!(
        !loaded_dump.contains("SECRET_TURN_ONE_USER_441")
            && !loaded_dump.contains("SECRET_TURN_ONE_ASSISTANT_441"),
        "Loaded Preview must discard pre-deletion render when delete_turn_content commits before return"
    );
    assert!(loaded_dump.contains("SECRET_TURN_TWO_USER_442"));
    assert!(loaded_dump.contains("RETAINED_TURN_THREE_USER_443"));

    // 2. Race `delete_turn_content(turn2)` against Cold `host.preview_public_agent_prompt`
    //    at the exact same post-render boundary.
    checkpoint.armed.store(true, Ordering::SeqCst);
    let cold_task = tokio::spawn({
        let host = host.clone();
        let agent_id = agent_id.clone();
        async move {
            host.preview_public_agent_prompt(
                &agent_id,
                "CHECK_COLD_REDACTION_FENCE".into(),
                AuthorityClass::OperatorInstruction,
                None,
            )
            .await
        }
    });
    tokio::time::timeout(Duration::from_secs(5), checkpoint.reached.notified()).await?;
    delete_turn_content(db, &agent_id, &turn2_id, None, Utc::now())?
        .expect("turn 2 deletion succeeds");
    checkpoint.release.notify_one();

    let cold_prompt = tokio::time::timeout(Duration::from_secs(5), cold_task)
        .await??
        .expect("cold preview retries cleanly after concurrent turn deletion");
    let cold_dump = cold_prompt.render_dump();
    assert!(
        !cold_dump.contains("SECRET_TURN_ONE_USER_441")
            && !cold_dump.contains("SECRET_TURN_TWO_USER_442")
            && !cold_dump.contains("SECRET_TURN_TWO_ASSISTANT_442"),
        "Cold Preview must discard pre-deletion render when delete_turn_content commits before return"
    );
    assert!(cold_dump.contains("RETAINED_TURN_THREE_USER_443"));
    assert!(cold_dump.contains("RETAINED_TURN_THREE_ASSISTANT_443"));

    drop((_refresh, _run_loop));
    host.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn loaded_and_cold_preview_discard_stale_output_when_prune_tombstone_commits_before_return(
) -> Result<()> {
    use crate::runtime::resident_input_evidence::{
        InputEvidenceFamily, InputEvidenceKey, InputEvidenceScope,
    };
    use crate::runtime_db::input_evidence_snapshot::prune_input_evidence_for_test_tx;

    let (_home, host, runtime) = stage3_host([
        "PRUNE_TURN_ONE_ASSISTANT_551",
        "PRUNE_TURN_TWO_ASSISTANT_552",
        "SURVIVING_TURN_THREE_ASSISTANT_553",
    ])
    .await?;
    let agent_id = runtime.agent_id().await?;
    let turn1_id = run_operator_turn(&runtime, &agent_id, "PRUNE_TURN_ONE_USER_551").await?;
    let turn2_id = run_operator_turn(&runtime, &agent_id, "PRUNE_TURN_TWO_USER_552").await?;
    let _turn3_id = run_operator_turn(&runtime, &agent_id, "SURVIVING_TURN_THREE_USER_553").await?;

    let _run_loop = runtime.pause_run_loop_for_monitor_test().await;
    let _refresh = runtime.hold_resource_refresh_for_test().await?;
    let db = host.runtime_db();
    let scope = InputEvidenceScope {
        agent_id: agent_id.clone(),
        identity_incarnation: runtime.inner.identity_incarnation,
    };
    let checkpoint = db.preview_before_return_checkpoint_for_tests().clone();

    let prune_turn_transcripts_and_turn = |target_turn_id: &str| -> Result<()> {
        db.transaction(|tx| {
            let transcript_ids: Vec<String> = tx
                .prepare(
                    "SELECT evidence_id FROM transcript_entries
                      WHERE agent_id = ?1 AND identity_incarnation = ?2 AND turn_id = ?3",
                )?
                .query_map(
                    rusqlite::params![scope.agent_id, scope.identity_incarnation, target_turn_id],
                    |row| row.get(0),
                )?
                .collect::<rusqlite::Result<_>>()?;
            let mut keys: Vec<InputEvidenceKey> = transcript_ids
                .into_iter()
                .map(|id| InputEvidenceKey::new(InputEvidenceFamily::Transcript, id))
                .collect();
            keys.push(InputEvidenceKey::new(
                InputEvidenceFamily::Turn,
                target_turn_id,
            ));
            let _ = prune_input_evidence_for_test_tx(tx, &scope, &keys)?;
            Ok(())
        })
    };

    // 1. Race pure `input_evidence_prune_tombstones` retention pruning (without
    //    `delete_turn_content` or changing `agent_states`) against Loaded Preview.
    checkpoint.armed.store(true, Ordering::SeqCst);
    let loaded_task = tokio::spawn({
        let runtime = runtime.clone();
        async move {
            runtime
                .preview_prompt(
                    "CHECK_LOADED_PRUNE_TOMBSTONE_FENCE".into(),
                    AuthorityClass::OperatorInstruction,
                )
                .await
        }
    });
    tokio::time::timeout(Duration::from_secs(5), checkpoint.reached.notified()).await?;
    prune_turn_transcripts_and_turn(&turn1_id)?;
    checkpoint.release.notify_one();

    let loaded_prompt = tokio::time::timeout(Duration::from_secs(5), loaded_task).await???;
    let loaded_dump = loaded_prompt.render_dump();
    assert!(
        !loaded_dump.contains("PRUNE_TURN_ONE_USER_551")
            && !loaded_dump.contains("PRUNE_TURN_ONE_ASSISTANT_551"),
        "Loaded Preview must discard pre-prune render when input_evidence_prune_tombstones advances before return"
    );
    assert!(loaded_dump.contains("PRUNE_TURN_TWO_USER_552"));
    assert!(loaded_dump.contains("SURVIVING_TURN_THREE_USER_553"));

    // 2. Race pure `input_evidence_prune_tombstones` retention pruning against
    //    Cold `host.preview_public_agent_prompt` at the exact same post-render fence.
    checkpoint.armed.store(true, Ordering::SeqCst);
    let cold_task = tokio::spawn({
        let host = host.clone();
        let agent_id = agent_id.clone();
        async move {
            host.preview_public_agent_prompt(
                &agent_id,
                "CHECK_COLD_PRUNE_TOMBSTONE_FENCE".into(),
                AuthorityClass::OperatorInstruction,
                None,
            )
            .await
        }
    });
    tokio::time::timeout(Duration::from_secs(5), checkpoint.reached.notified()).await?;
    prune_turn_transcripts_and_turn(&turn2_id)?;
    checkpoint.release.notify_one();

    let cold_prompt = tokio::time::timeout(Duration::from_secs(5), cold_task)
        .await??
        .expect("cold preview retries cleanly after concurrent retention prune");
    let cold_dump = cold_prompt.render_dump();
    assert!(
        !cold_dump.contains("PRUNE_TURN_ONE_USER_551")
            && !cold_dump.contains("PRUNE_TURN_TWO_USER_552")
            && !cold_dump.contains("PRUNE_TURN_TWO_ASSISTANT_552"),
        "Cold Preview must discard pre-prune render when input_evidence_prune_tombstones advances before return"
    );
    assert!(cold_dump.contains("SURVIVING_TURN_THREE_USER_553"));
    assert!(cold_dump.contains("SURVIVING_TURN_THREE_ASSISTANT_553"));

    drop((_refresh, _run_loop));
    host.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn loaded_and_cold_preview_fail_closed_when_agent_deletion_commits_before_return(
) -> Result<()> {
    let (_home, host, _default_runtime) = stage3_host([
        "PRIVATE_COLD_DELETE_REPLY_881",
        "PRIVATE_LOADED_DELETE_REPLY_882",
    ])
    .await?;
    let db = host.runtime_db();
    let checkpoint = db.preview_before_return_checkpoint_for_tests().clone();

    // 1. Cold `preview_public_agent_prompt` raced by `begin_public_agent_deletion`.
    let cold_agent = "preview-del-race-cold";
    host.create_public_named_agent(cold_agent, None, None, None)
        .await?;
    let cold_runtime = host.get_public_agent(cold_agent).await?;
    cold_runtime.wait_for_bootstrap().await?;
    run_operator_turn(&cold_runtime, cold_agent, "PRIVATE_COLD_DELETE_USER_881").await?;
    host.unload_runtime(cold_agent).await;

    checkpoint.armed.store(true, Ordering::SeqCst);
    let cold_preview = tokio::spawn({
        let host = host.clone();
        async move {
            host.preview_public_agent_prompt(
                cold_agent,
                "INSPECT_COLD_BEFORE_DELETE".into(),
                AuthorityClass::OperatorInstruction,
                None,
            )
            .await
        }
    });
    tokio::time::timeout(Duration::from_secs(5), checkpoint.reached.notified()).await?;
    let (_, cold_job, _) = host
        .begin_public_agent_deletion(cold_agent, false, "stage3-delete-race")
        .await?;
    checkpoint.release.notify_one();

    let cold_err = tokio::time::timeout(Duration::from_secs(5), cold_preview)
        .await??
        .expect_err("Cold Preview must discard pre-deletion prompt once agent enters Deleting");
    assert!(
        matches!(
            cold_err,
            PublicAgentError::Deleting { ref agent_id } if agent_id == cold_agent
        ),
        "expected PublicAgentError::Deleting, got: {cold_err:?}"
    );
    host.execute_deletion_job(cold_job).await?;

    // 2. Loaded `runtime.preview_prompt` raced by `begin_public_agent_deletion`.
    let loaded_agent = "preview-del-race-loaded";
    host.create_public_named_agent(loaded_agent, None, None, None)
        .await?;
    let loaded_runtime = host.get_public_agent(loaded_agent).await?;
    loaded_runtime.wait_for_bootstrap().await?;
    loaded_runtime.await_initial_resources().await;
    run_operator_turn(
        &loaded_runtime,
        loaded_agent,
        "PRIVATE_LOADED_DELETE_USER_882",
    )
    .await?;

    checkpoint.armed.store(true, Ordering::SeqCst);
    let loaded_preview = tokio::spawn({
        let loaded_runtime = loaded_runtime.clone();
        async move {
            loaded_runtime
                .preview_prompt(
                    "INSPECT_LOADED_BEFORE_DELETE".into(),
                    AuthorityClass::OperatorInstruction,
                )
                .await
        }
    });
    tokio::time::timeout(Duration::from_secs(5), checkpoint.reached.notified()).await?;
    let (_, loaded_job, _) = host
        .begin_public_agent_deletion(loaded_agent, false, "stage3-delete-race")
        .await?;
    checkpoint.release.notify_one();

    let loaded_err = tokio::time::timeout(Duration::from_secs(5), loaded_preview)
        .await??
        .expect_err("Loaded Preview must discard pre-deletion prompt once agent enters Deleting");
    assert!(
        loaded_err
            .downcast_ref::<PreviewAgentDeletingOrRetiredError>()
            .is_some(),
        "expected PreviewAgentDeletingOrRetiredError, got: {loaded_err:#}"
    );
    host.execute_deletion_job(loaded_job).await?;

    host.shutdown().await?;
    Ok(())
}
