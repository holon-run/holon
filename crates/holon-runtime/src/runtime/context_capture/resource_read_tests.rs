use super::*;
use crate::{
    host::RuntimeHost,
    runtime::tests::support::{context_config, StubProvider},
};

async fn resource_host() -> Result<(tempfile::TempDir, RuntimeHost, RuntimeHandle)> {
    let home = tempfile::tempdir()?;
    std::fs::write(
        home.path().join("config.json"),
        r#"{"model":{"default":"openai/gpt-5.4"}}"#,
    )?;
    let (host, runtime) = open_resource_host(home.path()).await?;
    Ok((home, host, runtime))
}

async fn open_resource_host(home: &std::path::Path) -> Result<(RuntimeHost, RuntimeHandle)> {
    let mut config = crate::config::AppConfig::load_with_home(Some(home.to_path_buf()))?;
    config.user_home_dir = None;
    let host = RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("unused")))?;
    let runtime = host.default_runtime().await?;
    Ok((host, runtime))
}

#[tokio::test]
async fn context_owner_acquisition_uses_the_ready_identity() -> Result<()> {
    let (_home, host, runtime) = resource_host().await?;
    runtime.control(crate::types::ControlAction::Stop).await?;
    let owner = &runtime.inner.mutation_owner;
    let token = owner.capture()?.unwrap().token;
    let db = host.runtime_db();
    db.transaction(|tx| {
        tx.execute_batch("ALTER TABLE agent_identities RENAME TO unavailable_identities;")?;
        Ok(())
    })?;
    let context = runtime
        .begin_context_capture()
        .await
        .and_then(|capture| Ok(capture.capture_published_root()?.token));
    let writer = runtime.begin_mutation().await.map(drop);
    db.transaction(|tx| {
        tx.execute_batch("ALTER TABLE unavailable_identities RENAME TO agent_identities;")?;
        Ok(())
    })?;
    assert_eq!(context?, token);
    let error = writer.unwrap_err();
    assert!(
        error
            .to_string()
            .contains("no such table: agent_identities"),
        "{error:#}"
    );
    host.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn context_owner_acquisition_rejects_a_replaced_runtime() -> Result<()> {
    use super::super::mutation_owner::MutationOwnerError;

    let (_home, host, old) = resource_host().await?;
    old.control(crate::types::ControlAction::Stop).await?;
    host.unload_runtime(old.inner.mutation_owner.agent_id())
        .await;
    let current = host.default_runtime().await?;
    current.wait_for_bootstrap().await?;
    assert_eq!(
        current.inner.identity_incarnation,
        old.inner.identity_incarnation
    );
    assert_ne!(current.instance_owner_epoch(), old.instance_owner_epoch());

    let error = old.begin_context_capture().await.map(drop).unwrap_err();
    assert!(matches!(
        error.downcast_ref::<MutationOwnerError>(),
        Some(MutationOwnerError::Replaced)
    ));
    drop(current.begin_context_capture().await?);
    host.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn context_owner_acquisition_rejects_an_old_incarnation() -> Result<()> {
    use super::super::state_mutation::RuntimeMutationIdentityRetired;

    let (_home, host, _default) = resource_host().await?;
    let agent_id = "context-owner-reincarnation";
    host.create_public_named_agent(agent_id, None, None, None)
        .await?;
    let old = host.get_public_agent(agent_id).await?;
    let (_, job, _) = host
        .begin_public_agent_deletion(agent_id, false, "context-test")
        .await?;
    host.execute_deletion_job(job).await?;
    host.create_public_named_agent(agent_id, None, None, None)
        .await?;
    let current = host.get_public_agent(agent_id).await?;
    current.wait_for_bootstrap().await?;
    assert!(current.inner.identity_incarnation > old.inner.identity_incarnation);

    let error = old.begin_context_capture().await.map(drop).unwrap_err();
    assert!(
        error
            .downcast_ref::<RuntimeMutationIdentityRetired>()
            .is_some(),
        "{error:#}"
    );
    drop(current.begin_context_capture().await?);
    host.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn ready_preview_bypasses_owner_and_storage_without_a_default_trigger() -> Result<()> {
    let (_home, host, runtime) = resource_host().await?;
    runtime.wait_for_bootstrap().await?;
    let run_loop = runtime.pause_run_loop_for_monitor_test().await;
    runtime.await_initial_resources().await;
    let refresh = runtime.hold_resource_refresh_for_test().await?;
    let original = runtime
        .preview_prompt(
            "inspect ready context".into(),
            AuthorityClass::OperatorInstruction,
        )
        .await?;
    let owner = runtime.inner.mutation_owner.reserve().await?;
    let root = owner
        .capture_ready_snapshot()?
        .context("missing Preview publication")?;
    assert_ne!(root.state.status, AgentStatus::Stopped);
    assert!(root
        .scheduling
        .as_ref()
        .unwrap()
        .active_default_trigger()?
        .is_none());

    let db = runtime.runtime_db();
    let writer = db.reader_pool_writer_weak_for_tests().upgrade().unwrap();
    let writes = writer.write_channel_admissions_for_tests()?;
    let ordinary = db.reader_pool_stats_for_tests().checkout_attempts;
    let preparation = db.preparation_pool_stats_for_tests().checkout_attempts;
    let cache_misses = db.evidence_cache().stats().misses;
    let denied = crate::diagnostics::io_probe::DenyResourceReaders::new();
    let captured = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        runtime.preview_prompt(
            "inspect ready context".into(),
            AuthorityClass::OperatorInstruction,
        ),
    )
    .await??;
    assert_eq!(denied.attempts(), 0);
    drop(denied);
    assert_eq!(db.reader_pool_stats_for_tests().checkout_attempts, ordinary);
    // `#6049` Stage 3: Ready Preview still bypasses `MutationOwner::reserve()`,
    // writer admissions, filesystem resource reads, and `ordinary` readers, while
    // performing two short `DEFERRED` checkouts on `preparation_readers` (one
    // warm cached context cut + one post-render deletion-fence verification)
    // with zero `VersionedEvidenceCache` body misses.
    assert_eq!(
        db.preparation_pool_stats_for_tests().checkout_attempts,
        preparation + 2
    );
    assert_eq!(db.evidence_cache().stats().misses, cache_misses);
    assert_eq!(writer.write_channel_admissions_for_tests()?, writes);
    assert_eq!(owner.capture_ready_snapshot()?.unwrap().token, root.token);
    assert_eq!(captured.identity, original.identity);
    assert_eq!(
        captured.rendered_system_prompt,
        original.rendered_system_prompt
    );
    assert!(captured
        .rendered_context_attachment
        .contains("inspect ready context"));

    let cancelled_runtime = runtime.clone();
    let cancelled = tokio::task::spawn_blocking(move || {
        let scope = crate::runtime_db::RuntimeDbReadScope::new(
            std::time::Instant::now() + std::time::Duration::from_secs(5),
        );
        scope.cancel();
        crate::runtime_db::read_block::with_scope(scope, || {
            tokio::runtime::Handle::current().block_on(async {
                tokio::time::timeout(
                    std::time::Duration::from_secs(2),
                    cancelled_runtime.preview_prompt(
                        "cancelled preview".into(),
                        AuthorityClass::OperatorInstruction,
                    ),
                )
                .await?
            })
        })
    })
    .await?;
    let error = cancelled
        .err()
        .context("Ready Preview ignored a cancelled read scope")?;
    assert_eq!(
        error
            .downcast_ref::<crate::runtime_db::RuntimeDbRetryableError>()
            .map(|error| error.operation()),
        Some("scoped reader"),
    );
    drop((owner, refresh, run_loop));
    host.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn ready_admission_uses_the_published_message_without_owner_or_sqlite() -> Result<()> {
    let (_home, host, runtime) = resource_host().await?;
    runtime.wait_for_bootstrap().await?;
    let run_loop = runtime.pause_run_loop_for_monitor_test().await;
    runtime.await_initial_resources().await;
    let message = runtime
        .enqueue(MessageEnvelope::new(
            runtime.instance_agent_id(),
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: None,
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: "capture the acknowledged input".into(),
            },
        ))
        .await
        .context("enqueue admission fixture")?;
    let before = runtime.inner.mutation_owner.capture()?.unwrap();
    let original = runtime
        .prepare_input_projection(&message, &before.state, None, None)
        .await?
        .context("canonical input did not fit")?;

    let refresh = runtime.hold_resource_refresh_for_test().await?;
    let owner = runtime.inner.mutation_owner.reserve().await?;
    let root = owner.capture_ready_snapshot()?.unwrap();
    let db = runtime.runtime_db();
    let writer = db.reader_pool_writer_weak_for_tests().upgrade().unwrap();
    let writes = writer.write_channel_admissions_for_tests()?;
    let ordinary = db.reader_pool_stats_for_tests().checkout_attempts;
    let preparation = db.preparation_pool_stats_for_tests().checkout_attempts;
    let cache_misses = db.evidence_cache().stats().misses;
    let denied = crate::diagnostics::io_probe::DenyResourceReaders::new();
    let mut modified = message.clone();
    modified.body = MessageBody::Text {
        text: "a different input with the same key".into(),
    };
    let (projected, rejected) = tokio::time::timeout(std::time::Duration::from_secs(2), async {
        let projected = runtime
            .prepare_input_projection(&message, &root.state, None, Some(&root))
            .await?;
        let rejected = runtime
            .prepare_input_projection(&modified, &root.state, None, Some(&root))
            .await?;
        Ok::<_, anyhow::Error>((projected, rejected))
    })
    .await??;
    assert_eq!(
        projected.context("Ready input did not fit")?.rendered,
        original.rendered
    );
    assert!(rejected.is_none());
    assert_eq!(denied.attempts(), 0);
    drop(denied);
    assert_eq!(db.reader_pool_stats_for_tests().checkout_attempts, ordinary);
    // `#6049` Stage 6: Ready Admission bypasses `MutationOwner::reserve()`,
    // writer admissions, filesystem resource reads, and `ordinary` readers,
    // performing one short `DEFERRED` checkout on `preparation_readers` per
    // projection check with zero `VersionedEvidenceCache` body misses.
    assert_eq!(
        db.preparation_pool_stats_for_tests().checkout_attempts,
        preparation + 2
    );
    assert_eq!(db.evidence_cache().stats().misses, cache_misses);
    assert_eq!(writer.write_channel_admissions_for_tests()?, writes);
    assert!(Arc::ptr_eq(
        &owner.capture_ready_snapshot()?.unwrap(),
        &root
    ));

    drop((owner, refresh, run_loop));
    host.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn ready_execution_uses_the_started_turn_without_owner_or_sqlite() -> Result<()> {
    use crate::runtime::scheduler_executor::{RunLoopPoll, SchedulerDecisionExecutor};

    let (_home, host, runtime) = resource_host().await?;
    runtime.wait_for_bootstrap().await?;
    let run_loop = runtime.pause_run_loop_for_monitor_test().await;
    runtime.await_initial_resources().await;
    let accepted = runtime
        .enqueue(MessageEnvelope::new(
            runtime.instance_agent_id(),
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: None,
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: "capture the started turn".into(),
            },
        ))
        .await
        .context("enqueue execution fixture")?;
    let RunLoopPoll::Message(scheduled) = SchedulerDecisionExecutor::new(&runtime).poll().await?
    else {
        anyhow::bail!("scheduler did not claim the operator input");
    };
    let message = &scheduled.message;
    assert_eq!(message.id, accepted.id);
    let plan = &scheduled.dispatch_plan;
    let continuation = plan.continuation_resolution.as_ref();
    let (turn_id, _) = runtime
        .begin_dispatch_turn(
            message,
            None,
            None,
            plan.execution_admission_provenance.clone(),
            &plan.prior_closure,
        )
        .await
        .context("start the claimed execution fixture")?;
    let original = runtime
        .prepare_loaded_context_prompt(message, continuation, None, &turn_id, None)
        .await?;

    let refresh = runtime.hold_resource_refresh_for_test().await?;
    let owner = runtime.inner.mutation_owner.reserve().await?;
    let root = owner.capture_ready_snapshot()?.unwrap();
    let db = runtime.runtime_db();
    let writer = db.reader_pool_writer_weak_for_tests().upgrade().unwrap();
    let writes = writer.write_channel_admissions_for_tests()?;
    let ordinary = db.reader_pool_stats_for_tests().checkout_attempts;
    let preparation = db.preparation_pool_stats_for_tests().checkout_attempts;
    let cache_misses = db.evidence_cache().stats().misses;
    let denied = crate::diagnostics::io_probe::DenyResourceReaders::new();
    let captured = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        runtime.prepare_loaded_context_prompt(message, continuation, None, &turn_id, None),
    )
    .await??;
    let error = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        runtime.prepare_loaded_context_prompt(message, continuation, None, "different-turn", None),
    )
    .await?
    .err()
    .context("Ready Execution accepted a different dispatch Turn")?;
    assert!(error
        .to_string()
        .contains("differs from the original dispatch Turn"));
    assert_eq!(denied.attempts(), 0);
    drop(denied);
    assert_eq!(db.reader_pool_stats_for_tests().checkout_attempts, ordinary);
    // `#6049` Stage 6: Ready Execution bypasses `MutationOwner::reserve()`,
    // writer admissions, filesystem resource reads, and `ordinary` readers,
    // using bounded `preparation_readers` checkouts (1 context cut + 1 deletion
    // fence verification on success, plus 1 context cut rejected before fence
    // on mismatched `dispatch_turn_id`) with zero `VersionedEvidenceCache` misses.
    assert_eq!(
        db.preparation_pool_stats_for_tests().checkout_attempts,
        preparation + 3
    );
    assert_eq!(db.evidence_cache().stats().misses, cache_misses);
    assert_eq!(writer.write_channel_admissions_for_tests()?, writes);
    assert!(Arc::ptr_eq(
        &owner.capture_ready_snapshot()?.unwrap(),
        &root
    ));
    assert_eq!(
        captured.rendered_system_prompt,
        original.rendered_system_prompt
    );
    assert!(captured
        .rendered_context_attachment
        .contains("capture the started turn"));

    drop((owner, refresh, scheduled, run_loop));
    host.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn preview_requalifies_tool_policy_after_a_committed_change() -> Result<()> {
    use crate::types::{AgentCapabilityFamily, AgentCapabilityPolicyRule, AgentPolicyEffect};

    let (_home, host, runtime) = resource_host().await?;
    runtime.control(crate::types::ControlAction::Stop).await?;
    runtime
        .preview_prompt(
            "before policy change".into(),
            AuthorityClass::OperatorInstruction,
        )
        .await?;
    let root = runtime.inner.mutation_owner.capture()?.unwrap();
    let identity = root.identity.as_deref().unwrap();
    let original = runtime
        .ready_context_tool_policy(identity)
        .context("policy not prepared")?;
    assert!(original.allows(AgentCapabilityFamily::AgentCreation));

    let mut policy = runtime
        .agent_capability_policy()
        .await?
        .context("canonical policy missing")?;
    policy.revision += 1;
    policy.rules.push(AgentCapabilityPolicyRule {
        family: AgentCapabilityFamily::AgentCreation,
        effect: AgentPolicyEffect::Deny,
    });
    host.runtime_db()
        .agent_canonical_relations()
        .upsert_capability_policy(&policy)?;
    assert!(runtime.ready_context_tool_policy(identity).is_none());

    runtime
        .preview_prompt(
            "after policy change".into(),
            AuthorityClass::OperatorInstruction,
        )
        .await?;
    let updated = runtime
        .ready_context_tool_policy(identity)
        .context("updated policy not prepared")?;
    assert!(!updated.allows(AgentCapabilityFamily::AgentCreation));
    assert_eq!(
        updated.allows(AgentCapabilityFamily::CoreAgent),
        original.allows(AgentCapabilityFamily::CoreAgent)
    );
    host.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn covered_preview_uses_the_publication_without_scope_tables() -> Result<()> {
    let (_home, host, runtime) = resource_host().await?;
    runtime.control(crate::types::ControlAction::Stop).await?;
    let original = runtime
        .preview_prompt(
            "inspect the publication".into(),
            AuthorityClass::OperatorInstruction,
        )
        .await?;
    let owner = &runtime.inner.mutation_owner;
    let token = owner.capture()?.unwrap().token;
    let checkpoint = &runtime.inner.context_capture_checkpoint;
    checkpoint.after_resources.store(true, Ordering::SeqCst);
    let preview = tokio::spawn({
        let runtime = runtime.clone();
        async move {
            runtime
                .preview_prompt(
                    "inspect the publication".into(),
                    AuthorityClass::OperatorInstruction,
                )
                .await
        }
    });
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        checkpoint.reached.notified(),
    )
    .await?;
    let db = host.runtime_db();
    let hide = db.transaction(|tx| {
        tx.execute_batch(
            "ALTER TABLE agent_states RENAME TO unavailable_agent_states;
                 ALTER TABLE work_domain_current RENAME TO unavailable_work_domain_current;
                 ALTER TABLE task_domain_current RENAME TO unavailable_task_domain_current;",
        )?;
        Ok(())
    });
    checkpoint.release.notify_one();
    hide?;
    let captured = tokio::time::timeout(std::time::Duration::from_secs(5), preview).await;
    db.transaction(|tx| {
        tx.execute_batch(
            "ALTER TABLE unavailable_agent_states RENAME TO agent_states;
                 ALTER TABLE unavailable_work_domain_current RENAME TO work_domain_current;
                 ALTER TABLE unavailable_task_domain_current RENAME TO task_domain_current;",
        )?;
        Ok(())
    })?;
    // `#6049` Stage 3: Preview validates `agent_states`, `work_domain_current`,
    // and `task_domain_current` inside its short `DEFERRED` cut and must fail
    // closed when those scope/domain tables are unavailable, without mutating
    // the held `MutationOwner` publication.
    let error = captured??.expect_err("Preview must fail closed without scope/domain tables");
    assert!(
        error.to_string().contains("no such table"),
        "expected missing scope/domain table failure, got: {error:#}"
    );
    assert_eq!(owner.capture()?.unwrap().token, token);
    let recovered = runtime
        .preview_prompt(
            "inspect the publication".into(),
            AuthorityClass::OperatorInstruction,
        )
        .await?;
    assert_eq!(recovered.identity.agent_id, original.identity.agent_id);
    assert!(recovered
        .rendered_context_attachment
        .contains("inspect the publication"));
    assert_eq!(owner.capture()?.unwrap().token, token);
    host.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn loaded_context_publishes_renamed_identity_and_recovers_known_ack() -> Result<()> {
    let (_home, host, runtime) = resource_host().await?;
    runtime.control(crate::types::ControlAction::Stop).await?;
    let owner = &runtime.inner.mutation_owner;
    let agent_id = owner.agent_id();
    let prompt = runtime
        .preview_prompt(
            "original identity".into(),
            AuthorityClass::OperatorInstruction,
        )
        .await?;
    let original = owner.capture()?.unwrap();
    let original_identity = original.identity.as_ref().unwrap();
    assert_eq!(prompt.identity.name, original_identity.name);

    let checkpoint = &runtime.inner.context_capture_checkpoint;
    checkpoint.after_resources.store(true, Ordering::SeqCst);
    let racing_preview = tokio::spawn({
        let runtime = runtime.clone();
        async move {
            runtime
                .preview_prompt("racing rename".into(), AuthorityClass::OperatorInstruction)
                .await
        }
    });
    let timeout = std::time::Duration::from_secs(5);
    tokio::time::timeout(timeout, checkpoint.reached.notified()).await?;
    let rename = tokio::time::timeout(
        timeout,
        host.rename_agent(agent_id, "First name", "context-test", None),
    )
    .await;
    checkpoint.release.notify_one();
    rename??;
    let prompt = tokio::time::timeout(timeout, racing_preview).await???;
    assert_eq!(prompt.identity.name.as_deref(), Some("First name"));
    let renamed = owner.capture()?.unwrap();
    assert_eq!(
        renamed.identity.as_ref().unwrap().name.as_deref(),
        Some("First name")
    );
    assert!(Arc::ptr_eq(
        original.scheduling.as_ref().unwrap(),
        renamed.scheduling.as_ref().unwrap()
    ));

    host.fail_next_external_mutation_publication();
    let error = host
        .rename_agent(agent_id, "Recovered name", "context-test", None)
        .await
        .unwrap_err();
    assert!(error
        .to_string()
        .contains("publication requires reconciliation"));
    assert!(matches!(
        owner.capture(),
        Err(super::super::mutation_owner::MutationOwnerError::NeedsReconcile(_))
    ));
    let prompt = runtime
        .preview_prompt(
            "recovered identity".into(),
            AuthorityClass::OperatorInstruction,
        )
        .await?;
    assert_eq!(prompt.identity.name.as_deref(), Some("Recovered name"));
    let recovered = owner.capture()?.unwrap();
    assert_eq!(
        recovered.identity.as_ref().unwrap().revision,
        original_identity.revision + 2
    );
    assert_eq!(
        host.runtime_db()
            .audit_events()
            .recent(Some(agent_id), 100)?
            .iter()
            .filter(|event| event.kind == "agent_renamed")
            .count(),
        2
    );
    assert_ne!(
        original_identity.name,
        recovered.identity.as_ref().unwrap().name
    );
    host.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn loaded_context_resolves_unknown_rename_from_original_audit() -> Result<()> {
    let (_home, host, runtime) = resource_host().await?;
    runtime.control(crate::types::ControlAction::Stop).await?;
    let owner = &runtime.inner.mutation_owner;
    let before = owner.capture()?.unwrap().identity.clone().unwrap();
    {
        let mut reservation = owner.reserve().await?;
        reservation.begin_identity_rename(crate::ids::audit_event_id(), before.clone())?;
    }
    let prompt = runtime
        .preview_prompt(
            "rename rolled back".into(),
            AuthorityClass::OperatorInstruction,
        )
        .await?;
    assert_eq!(prompt.identity.name, before.name);

    let operation = crate::ids::audit_event_id();
    {
        let mut reservation = owner.reserve().await?;
        reservation.begin_identity_rename(operation.clone(), before.clone())?;
        host.runtime_db().agent_identities().rename(
            &before,
            "Committed name",
            "context-test",
            None,
            &operation,
        )?;
    }
    drop(runtime.begin_context_capture().await?);
    let prompt = runtime
        .preview_prompt(
            "rename committed".into(),
            AuthorityClass::OperatorInstruction,
        )
        .await?;
    assert_eq!(prompt.identity.name.as_deref(), Some("Committed name"));
    assert_eq!(
        owner
            .capture()?
            .unwrap()
            .identity
            .as_ref()
            .unwrap()
            .revision,
        before.revision + 1
    );
    assert!(host
        .runtime_db()
        .audit_events()
        .has_event_by_id(&operation)?);
    host.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn legacy_completion_delivery_recovers_then_uses_the_published_work_view() -> Result<()> {
    use crate::runtime_db::cold_fixture::ColdFixtureWriter;
    use crate::types::{ControlAction, DeliverySummaryRecord, WorkItemRecord};

    let (home, host, runtime) = resource_host().await?;
    runtime.control(ControlAction::Stop).await?;
    let agent_id = runtime.agent_id().await?;
    let db = runtime.inner.runtime_db.clone();
    host.shutdown().await?;
    drop((runtime, host));

    let fixture = ColdFixtureWriter::new(&db, &agent_id)?;
    let legacy = WorkItemRecord::new(&agent_id, "legacy work", WorkItemState::Completed);
    fixture.insert_work(&legacy)?;
    let mut absent = WorkItemRecord::new(&agent_id, "no legacy summary", WorkItemState::Completed);
    absent.result_summary = Some("WORK_FALLBACK_WITHOUT_DELIVERY".into());
    fixture.insert_work(&absent)?;
    let mut summary = DeliverySummaryRecord::new(
        &agent_id,
        &legacy.id,
        "LEGACY_DELIVERY_FROM_DISK",
        None,
        None,
    );
    db.evidence().append_delivery_summary(&summary)?;
    let mut empty = DeliverySummaryRecord::new(&agent_id, &legacy.id, "", None, None);
    empty.created_at = summary.created_at + chrono::Duration::seconds(1);
    db.evidence().append_delivery_summary(&empty)?;
    drop(db);

    let (host, runtime) = open_resource_host(home.path()).await?;
    let preview = || {
        runtime.preview_prompt(
            "read completion".into(),
            AuthorityClass::OperatorInstruction,
        )
    };
    let initial = preview().await?.rendered.rendered_context_attachment;
    assert!(initial.contains("LEGACY_DELIVERY_FROM_DISK"));
    assert!(initial.contains("WORK_FALLBACK_WITHOUT_DELIVERY"));

    let db = &runtime.inner.runtime_db;
    db.transaction(|tx| {
        tx.execute_batch(
            "ALTER TABLE delivery_summaries RENAME TO unavailable_delivery_summaries",
        )?;
        Ok(())
    })?;
    let warm = preview().await;
    db.transaction(|tx| {
        tx.execute_batch(
            "ALTER TABLE unavailable_delivery_summaries RENAME TO delivery_summaries",
        )?;
        Ok(())
    })?;
    let warm = warm?.rendered.rendered_context_attachment;
    assert!(warm.contains("LEGACY_DELIVERY_FROM_DISK"));
    assert!(warm.contains("WORK_FALLBACK_WITHOUT_DELIVERY"));

    summary.text = "LEGACY_DELIVERY_AFTER_REPOSITORY_WRITE".into();
    db.evidence().append_delivery_summary(&summary)?;
    let updated = preview().await?.rendered.rendered_context_attachment;
    assert!(updated.contains("LEGACY_DELIVERY_AFTER_REPOSITORY_WRITE"));
    assert!(!updated.contains("LEGACY_DELIVERY_FROM_DISK"));
    host.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn completed_work_item_result_summary_precedes_legacy_delivery_summary() -> Result<()> {
    let (_home, host, runtime) = resource_host().await?;
    let work = runtime
        .create_work_item(
            "completion consumer".into(),
            Some(crate::types::WorkItemPlanStatus::NeedsInput),
            None,
            Vec::new(),
        )
        .await?;
    let completed = runtime
        .complete_work_item_with_report(
            work.id.clone(),
            WorkItemCompletionAuthority::Control,
            "ORIGINAL_COMPLETION_BODY".into(),
            Vec::new(),
            None,
            None,
            None,
            None,
            None,
            None,
            Vec::new(),
        )
        .await?
        .into_record();
    assert_eq!(completed.state, WorkItemState::Completed);
    runtime
        .inner
        .storage
        .append_delivery_summary(&crate::types::DeliverySummaryRecord::new(
            runtime.agent_id().await?,
            &work.id,
            "LEGACY_MUST_NOT_REPLACE_RESULT",
            None,
            None,
        ))?;
    let prompt = runtime
        .preview_prompt(
            "read completion".into(),
            AuthorityClass::OperatorInstruction,
        )
        .await?;
    assert!(prompt
        .rendered_context_attachment
        .contains("ORIGINAL_COMPLETION_BODY"));
    assert!(!prompt
        .rendered_context_attachment
        .contains("LEGACY_MUST_NOT_REPLACE_RESULT"));
    host.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn workspace_skill_prompt_keeps_bare_skills_root_and_its_activations_hidden() -> Result<()> {
    use crate::types::{ActiveSkillRecord, SkillActivationSource, SkillActivationState};
    use holon_system::{WorkspaceAccessMode, WorkspaceProjectionKind};

    let (_home, host, runtime) = resource_host().await?;
    let workspace = tempfile::tempdir()?;
    let root = workspace.path().canonicalize()?;
    let entry = host.ensure_workspace_entry(root.clone())?;
    runtime.attach_workspace(&entry).await?;
    runtime
        .enter_workspace(
            &entry,
            WorkspaceProjectionKind::CanonicalRoot,
            WorkspaceAccessMode::SharedRead,
            Some(root.clone()),
            None,
        )
        .await?;

    let product = root.join("skills/product-a/SKILL.md");
    std::fs::create_dir_all(product.parent().unwrap())?;
    std::fs::write(&product, "PRODUCT_A_DESCRIPTION")?;
    let preview =
        || runtime.preview_prompt("inspect skills".into(), AuthorityClass::OperatorInstruction);
    let initial = preview().await?.rendered.rendered_context_attachment;
    assert!(!initial.contains("PRODUCT_A_DESCRIPTION"));
    assert!(!initial.contains(product.to_str().unwrap()));

    // Persist a real activation for the distribution-library skill; it must stay hidden.
    let mut mutation = runtime.begin_mutation().await?;
    let skill = crate::skills::load_catalog_for_scope(
        crate::types::SkillScope::Workspace,
        &root.join("skills"),
    )?
    .pop()
    .expect("product skill fixture");
    let agent_id = mutation.state.id.clone();
    mutation.state.active_skills.push(ActiveSkillRecord {
        skill_id: skill.skill_id.clone(),
        name: skill.name,
        path: skill.path,
        scope: skill.scope,
        agent_id,
        activation_source: SkillActivationSource::ImplicitFromCatalog,
        activation_state: SkillActivationState::SessionActive,
        activated_at_turn: 0,
    });
    mutation.persist_state(&runtime.inner.storage).await?;
    drop(mutation);
    let active = preview().await?.rendered.rendered_context_attachment;
    assert!(!active.contains("Active skills ("));
    assert!(!active.contains(&skill.skill_id));

    let curated = root.join(".codex/skills/curated/SKILL.md");
    std::fs::create_dir_all(curated.parent().unwrap())?;
    std::fs::write(&curated, "CURATED_DESCRIPTION")?;
    runtime.refresh_context_resources().await?;
    let shown = preview().await?.rendered.rendered_context_attachment;
    assert!(shown.contains("CURATED_DESCRIPTION"));
    for leaked in [
        "product-a",
        "PRODUCT_A_DESCRIPTION",
        product.to_str().unwrap(),
        &skill.skill_id,
        "distribution_library",
    ] {
        assert!(!shown.contains(leaked), "{leaked} leaked into the prompt");
    }
    assert!(!shown.contains("Active skills ("));

    std::fs::remove_file(curated)?;
    runtime.refresh_context_resources().await?;
    let cleared = preview().await?.rendered.rendered_context_attachment;
    assert!(!cleared.contains("PRODUCT_A_DESCRIPTION"));
    assert!(!cleared.contains(&skill.skill_id));
    assert!(!cleared.contains("CURATED_DESCRIPTION"));
    host.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn actual_context_capture_preserves_reader_errors_and_recovers() -> Result<()> {
    let home = tempfile::tempdir()?;
    let runtime = RuntimeHandle::new(
        "resource-quota",
        home.path().to_path_buf(),
        None::<crate::types::WorkspaceEntry>,
        String::new(),
        Arc::new(StubProvider::new("unused")),
        "resource-quota".into(),
        context_config(),
    )?;
    let mut config = (*runtime.inner.config_snapshot.load_full()).clone();
    config.user_home_dir = None;
    runtime.inner.config_snapshot.store(Arc::new(config));
    // A genuine reader error must not be rewritten as exhaustion.
    std::fs::write(home.path().join("AGENTS.md"), [0xff])?;
    assert!(runtime.refresh_context_resources().await.is_err());
    let error = runtime
        .preview_prompt("inspect".into(), AuthorityClass::OperatorInstruction)
        .await
        .err()
        .expect("invalid guidance must remain a reader error");
    assert_ne!(
        crate::runtime_error::describe_runtime_error(&error).code,
        "context_resource_exhausted"
    );
    std::fs::remove_file(home.path().join("AGENTS.md"))?;
    runtime.refresh_context_resources().await?;
    runtime
        .preview_prompt("inspect".into(), AuthorityClass::OperatorInstruction)
        .await?;
    Ok(())
}
