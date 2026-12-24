use super::*;
use crate::{daemon::read_quarantine_report, startup::StartupObservation};

fn reject_constructor(host: &RuntimeHost, agent_id: &str) {
    let incarnation = host.active_agent_identity(agent_id).unwrap().incarnation;
    host.inner.test_constructor_outcomes.lock().unwrap().insert(
        agent_id.to_owned(),
        crate::runtime::AgentConstructorQuarantine {
            agent_id: agent_id.to_owned(),
            incarnation,
        }
        .into(),
    );
}

#[tokio::test]
async fn quarantine_startup_recovery_continues_past_isolated_candidate() {
    let (_home, host) = canonical_test_host();
    for id in ["a-healthy", "b-isolated", "c-healthy"] {
        seed_observed_startup_owner(&host, id).await;
    }
    let host = restart_fixture_host(host).await;
    let observation = StartupObservation::with_id("startup_synthetic_recovery".into());
    host.begin_quarantine_report(&observation).await;
    let before = host
        .agent_storage("b-isolated")
        .unwrap()
        .latest_task_record("task-b-isolated")
        .unwrap();
    reject_constructor(&host, "b-isolated");
    host.recover_startup_observed(&observation).await.unwrap();
    for id in ["a-healthy", "c-healthy"] {
        assert!(host.try_get_loaded_runtime(id).await.is_some(), "{id}");
    }
    assert!(host.try_get_loaded_runtime("b-isolated").await.is_none());
    let after = host
        .agent_storage("b-isolated")
        .unwrap()
        .latest_task_record("task-b-isolated")
        .unwrap();
    assert_eq!(
        before.unwrap().status,
        after.unwrap().status,
        "skipped constructor must not fabricate a task transition"
    );
    let report = serde_json::to_value(read_quarantine_report(host.config().as_ref())).unwrap();
    assert_eq!(report["status"], "available", "{report}");
    assert_eq!(
        report["summary"]["current"]["startup_id"],
        "startup_synthetic_recovery"
    );
    assert_eq!(
        report["summary"]["current"]["entries"][0]["agent_id"],
        "b-isolated"
    );
    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn provider_recovery_constructor_quarantine_retries_the_real_startup_path(
) -> anyhow::Result<()> {
    use crate::runtime::resident_input_evidence::InputEvidenceScope;
    use crate::runtime_db::{
        evidence::append_message_tx,
        input_evidence_snapshot::{register_committed_input_evidence_tx, CanonicalInputEvidence},
        repositories::{upsert_queue_entry_tx, upsert_turn_record_tx},
    };
    use crate::types::{
        AdmissionContext, MessageDeliverySurface, QueueEntryRecord, QueueEntryStatus, TurnRecord,
        TurnTerminalKind, TurnTerminalSummary, TurnTriggerSummary,
    };

    let (_home, host) = canonical_test_host();
    let isolated = "b-unproven-recovery";
    for id in ["a-healthy", isolated] {
        seed_observed_startup_owner(&host, id).await;
    }
    let runtime = host
        .activate_agent(isolated, RuntimeActivationReason::AgentLifecycle)
        .await?;
    let incarnation = host.active_agent_identity(isolated)?.incarnation;
    let scope = InputEvidenceScope {
        agent_id: isolated.into(),
        identity_incarnation: incarnation,
    };
    let source = MessageEnvelope::new(
        isolated,
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "original input".into(),
        },
    );
    let turn_id = "turn-provider-constructor-test";
    let mut recovery = MessageEnvelope::new(
        isolated,
        MessageKind::InternalFollowup,
        MessageOrigin::System {
            subsystem: "model_lineage_recovery".into(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Next,
        MessageBody::Text {
            text: "automatic fallback".into(),
        },
    )
    .with_admission(
        MessageDeliverySurface::RuntimeSystem,
        AdmissionContext::RuntimeOwned,
    );
    recovery.causation_id = Some(source.id.clone());
    recovery
        .source_refs
        .insert("source_message_id".into(), source.id.clone());
    recovery
        .source_refs
        .insert("source_turn_id".into(), turn_id.into());
    recovery.metadata = Some(serde_json::json!({"provider_recovery": {
        "fallback_model_ref": "anthropic/claude-sonnet-4-6",
        "source_message_id": source.id, "source_turn_id": turn_id,
        "source_terminal_kind": "deferred_to_fallback", "source_round": 1
    }}));
    let (source, recovery) = host.runtime_db().transaction(|tx| {
        let (source, _) = append_message_tx(tx, &source)?;
        let (recovery, _) = append_message_tx(tx, &recovery)?;
        register_committed_input_evidence_tx(
            tx,
            &scope,
            &[
                CanonicalInputEvidence::Message(source.clone()),
                CanonicalInputEvidence::Message(recovery.clone()),
            ],
        )?;
        Ok((source, recovery))
    })?;
    // Queue membership alone cannot cause a constructor quarantine. A
    // current Task makes this recovery source an independent strong root.
    let now = Utc::now();
    crate::runtime::tests::support::persist_task_transition(
        &runtime,
        &TaskRecord {
            id: "task-provider-recovery-owner".into(),
            agent_id: isolated.into(),
            kind: TaskKind::CommandTask,
            status: TaskStatus::Running,
            created_at: now,
            updated_at: now,
            parent_message_id: Some(recovery.id.clone()),
            work_item_id: None,
            summary: None,
            detail: None,
            recovery: None,
        },
        "startup_provider_recovery_owner_fixture",
    )
    .await?;
    drop(runtime);
    host.unload_runtime(isolated).await;
    host.runtime_db().transaction(|tx| {
        upsert_queue_entry_tx(
            tx,
            &QueueEntryRecord {
                message_id: recovery.id.clone(),
                agent_id: isolated.into(),
                priority: recovery.priority.clone(),
                status: QueueEntryStatus::Queued,
                created_at: recovery.created_at,
                updated_at: recovery.created_at,
            },
        )?;
        Ok(())
    })?;
    let host = restart_fixture_host(host).await;
    let observation = StartupObservation::with_id("startup_provider_recovery_scope".into());
    host.begin_quarantine_report(&observation).await;
    // Inspect bootstrap registration before the scheduler consumes the fixture.
    let (_, dispatch) = host.recover_startup_deferred_observed(&observation).await?;
    assert!(host.try_get_loaded_runtime("a-healthy").await.is_some());
    assert!(host.try_get_loaded_runtime(isolated).await.is_none());
    let report = || serde_json::to_value(read_quarantine_report(host.config().as_ref())).unwrap();
    assert_eq!(
        report()["summary"]["current"]["entries"][0]["reason"],
        "current_provider_recovery_evidence_unproven"
    );
    assert!(host.retry_constructor_quarantine(isolated).await.is_err());
    assert!(host.agent_is_quarantined(isolated, incarnation).await);
    assert!(host.try_get_loaded_runtime(isolated).await.is_none());

    // Normal retry reads authentic new evidence, not a bypass of the gate.
    host.runtime_db().transaction(|tx| {
        let mut turn = TurnRecord::new(isolated, turn_id, 1);
        turn.trigger = Some(TurnTriggerSummary::from_message(&source));
        turn.input_message_ids = vec![source.id.clone()];
        turn.terminal = Some(TurnTerminalSummary {
            kind: TurnTerminalKind::Completed,
            reason: None,
            no_brief_reason: None,
            completed_at: Utc::now(),
            duration_ms: 1,
        });
        upsert_turn_record_tx(tx, &turn)?;
        register_committed_input_evidence_tx(tx, &scope, &[CanonicalInputEvidence::Turn(turn)])?;
        Ok(())
    })?;
    assert_eq!(
        host.retry_constructor_quarantine(isolated).await?,
        incarnation
    );
    assert!(!host.agent_is_quarantined(isolated, incarnation).await);
    assert!(host.try_get_loaded_runtime(isolated).await.is_some());
    assert_eq!(
        report()["summary"]["current"]["entries"],
        serde_json::json!([])
    );
    dispatch.release();
    host.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn strict_input_reference_missing_quarantines_one_agent_and_retries_after_repair(
) -> anyhow::Result<()> {
    use crate::runtime::resident_input_evidence::InputEvidenceScope;
    use crate::runtime_db::{
        evidence::append_message_tx,
        input_evidence_snapshot::{register_committed_input_evidence_tx, CanonicalInputEvidence},
        repositories::upsert_turn_record_tx,
    };
    use crate::types::{
        AuthorityClass, MessageBody, MessageEnvelope, MessageKind, MessageOrigin, Priority,
        TurnRecord, TurnTerminalKind, TurnTerminalSummary, TurnTriggerSummary,
    };

    let (_home, host) = canonical_test_host();
    let isolated = "b-missing-strict-reference";
    for id in ["a-healthy", isolated] {
        seed_observed_startup_owner(&host, id).await;
    }
    let incarnation = host.active_agent_identity(isolated)?.incarnation;
    let scope = InputEvidenceScope {
        agent_id: isolated.into(),
        identity_incarnation: incarnation,
    };
    let source = MessageEnvelope::new(
        isolated,
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "original input".into(),
        },
    );
    let turn_id = "turn-strict-reference-missing";
    // Seed a completed turn whose completion input strictly references the
    // source message, then corrupt the canonical row with no tombstone:
    // persistent agent-local data loss (#4976).
    host.runtime_db().transaction(|tx| {
        let (source, _) = append_message_tx(tx, &source)?;
        let mut turn = TurnRecord::new(isolated, turn_id, 1);
        turn.trigger = Some(TurnTriggerSummary::from_message(&source));
        turn.input_message_ids = vec![source.id.clone()];
        turn.terminal = Some(TurnTerminalSummary {
            kind: TurnTerminalKind::Completed,
            reason: None,
            no_brief_reason: None,
            completed_at: chrono::Utc::now(),
            duration_ms: 1,
        });
        upsert_turn_record_tx(tx, &turn)?;
        register_committed_input_evidence_tx(
            tx,
            &scope,
            &[
                CanonicalInputEvidence::Message(source),
                CanonicalInputEvidence::Turn(turn),
            ],
        )?;
        Ok(())
    })?;
    host.runtime_db().connection()?.execute(
        "DELETE FROM messages WHERE agent_id=?1 AND evidence_id=?2",
        rusqlite::params![isolated, source.id],
    )?;

    let host = restart_fixture_host(host).await;
    let observation = StartupObservation::with_id("startup_strict_reference_missing".into());
    host.begin_quarantine_report(&observation).await;
    let tracker = crate::daemon::RuntimeStartupProgressTracker::starting_at(
        crate::daemon::RuntimeStartupPhase::Reconciling,
    );
    host.install_startup_progress_tracker(tracker.clone());
    let (_, dispatch) = host.recover_startup_deferred_observed(&observation).await?;
    // The bulkhead isolates only the corrupt agent; startup continues.
    assert!(host.try_get_loaded_runtime("a-healthy").await.is_some());
    assert!(host.try_get_loaded_runtime(isolated).await.is_none());
    assert!(host.agent_is_quarantined(isolated, incarnation).await);
    assert_eq!(
        tracker.snapshot().progress.quarantined,
        1,
        "{:?}",
        tracker.snapshot()
    );
    // The persisted v2 summary, the control status snapshot, and the
    // startup progress counter agree on the same isolation.
    let report = || serde_json::to_value(read_quarantine_report(host.config().as_ref())).unwrap();
    assert_eq!(report()["summary"]["version"], 2);
    assert_eq!(
        report()["summary"]["current"]["entries"][0]["agent_id"],
        isolated
    );
    assert_eq!(
        report()["summary"]["current"]["entries"][0]["reason"],
        "bootstrap_state_inconsistent"
    );
    assert_eq!(
        report()["summary"]["current"]["entries"][0]["detail_code"],
        "input_evidence_reference_missing"
    );
    let (agents, omitted) = host.quarantined_agent_activity().await;
    assert_eq!(omitted, 0);
    assert_eq!(agents.len(), host.quarantined_agent_count().await);
    assert_eq!(
        agents.as_slice(),
        [holon_client::wire::RuntimeActivityQuarantinedAgent {
            agent_id: isolated.into(),
            stage: holon_client::wire::RuntimeActivityQuarantineStage::StorageConstructor,
            reason: holon_client::wire::RuntimeActivityQuarantineReason::BootstrapStateInconsistent,
            detail_code: Some(
                holon_client::wire::RuntimeActivityQuarantineDetailCode::InputEvidenceReferenceMissing
            ),
        }]
    );
    // Repair the persistent inconsistency, then retry through the explicit
    // operator path; the retry reads real evidence, not a bypass.
    host.runtime_db().transaction(|tx| {
        let (repaired, _) = append_message_tx(tx, &source)?;
        register_committed_input_evidence_tx(
            tx,
            &scope,
            &[CanonicalInputEvidence::Message(repaired)],
        )?;
        Ok(())
    })?;
    assert_eq!(
        host.retry_constructor_quarantine(isolated).await?,
        incarnation
    );
    assert!(!host.agent_is_quarantined(isolated, incarnation).await);
    assert!(host.try_get_loaded_runtime(isolated).await.is_some());
    assert_eq!(
        report()["summary"]["current"]["entries"],
        serde_json::json!([])
    );
    dispatch.release();
    host.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn same_incarnation_work_and_task_projection_conflicts_isolate_only_their_owners(
) -> anyhow::Result<()> {
    use crate::types::{TaskKind, TaskRecord, TaskStatus, WorkItemPlanStatus};

    let (_home, host) = canonical_test_host();
    let healthy = "a-projection-healthy";
    let work_owner = host.config().default_agent_id.clone();
    let task_owner = "c-projection-task";
    for id in [healthy, work_owner.as_str(), task_owner] {
        seed_observed_startup_owner(&host, id).await;
    }

    let work_runtime = host
        .activate_agent(&work_owner, RuntimeActivationReason::AgentLifecycle)
        .await?;
    let work = work_runtime
        .create_work_item(
            "canonical Work objective".into(),
            Some(WorkItemPlanStatus::Ready),
            None,
            Vec::new(),
        )
        .await?;
    drop(work_runtime);
    let task_runtime = host
        .activate_agent(task_owner, RuntimeActivationReason::AgentLifecycle)
        .await?;
    let task = TaskRecord {
        id: "task-constructor-projection-conflict".into(),
        agent_id: task_owner.into(),
        kind: TaskKind::CommandTask,
        status: TaskStatus::Running,
        created_at: Utc::now(),
        updated_at: Utc::now(),
        parent_message_id: None,
        work_item_id: None,
        summary: None,
        detail: None,
        recovery: None,
    };
    crate::runtime::tests::support::persist_task_transition(
        &task_runtime,
        &task,
        "startup_projection_conflict_fixture",
    )
    .await?;
    drop(task_runtime);

    let config = host.config().as_ref().clone();
    host.shutdown().await?;
    drop(host);
    {
        let db = rusqlite::Connection::open(config.runtime_db_path())?;
        assert_eq!(
            db.execute(
                "UPDATE work_items SET revision=revision+1 WHERE work_item_id=?1",
                [&work.id],
            )?,
            1
        );
        assert_eq!(
            db.execute(
                "UPDATE tasks SET summary='conflicting projection' WHERE task_id=?1",
                [&task.id],
            )?,
            1
        );
    }

    let observation = StartupObservation::with_id("startup_projection_conflicts".into());
    {
        use crate::runtime::AgentRecoveryConstructorQuarantine;
        use crate::runtime_db::input_evidence_snapshot::ConstructorQuarantineSource;

        let lease =
            crate::runtime_db::RuntimeDbLock::try_lock(config.runtime_db_maintenance_lock_path())?;
        let error = RuntimeHost::prepare_runtime_storage_with_maintenance_lease(&config, &lease)
            .expect_err("strict preparation must reject a certified Work conflict");
        let failure = AgentRecoveryConstructorQuarantine::from_error(&error)
            .ok_or_else(|| anyhow!("expected a certified default Work conflict: {error:#}"))?;
        assert_eq!(failure.agent_id, work_owner);
        assert_eq!(
            failure.kind,
            ConstructorQuarantineSource::WorkProjectionConflict
        );
        RuntimeHost::prepare_runtime_storage_for_daemon_startup_with_maintenance_lease(
            &config,
            &lease,
            &observation,
        )?;
    }

    let host = RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("done")))?;
    host.begin_quarantine_report(&observation).await;
    let (_, dispatch) = host.recover_startup_deferred_observed(&observation).await?;
    assert!(host.try_get_loaded_runtime(healthy).await.is_some());
    for id in [work_owner.as_str(), task_owner] {
        assert!(host.try_get_loaded_runtime(id).await.is_none());
        assert!(
            host.agent_is_quarantined(id, host.active_agent_identity(id)?.incarnation)
                .await
        );
    }
    let (entries, omitted) = host.quarantined_agent_activity().await;
    assert_eq!(omitted, 0);
    assert_eq!(
        entries
            .iter()
            .map(|e| e.agent_id.as_str())
            .collect::<std::collections::BTreeSet<_>>(),
        std::collections::BTreeSet::from([work_owner.as_str(), task_owner])
    );
    for entry in entries {
        assert_eq!(
            entry.reason,
            holon_client::wire::RuntimeActivityQuarantineReason::BootstrapStateInconsistent
        );
        assert!(entry.detail_code.is_none());
    }
    dispatch.release();
    host.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn work_projection_conflicts_outside_current_scope_are_fatal_not_quarantined(
) -> anyhow::Result<()> {
    use crate::runtime::AgentRecoveryConstructorQuarantine;
    use crate::types::{AgentIdentityRecord, TaskKind, TaskRecord, TaskStatus, WorkItemPlanStatus};

    for (mutation, expected) in [
        (
            "identity_incarnation=1",
            "Work normalized/payload projection mismatch",
        ),
        (
            "agent_id='foreign-owner'",
            "Work canonical ID belongs to another agent",
        ),
    ] {
        let (_home, host) = canonical_test_host();
        let owner = "work-scope-owner";
        let mut identity = AgentIdentityRecord::new(
            owner,
            AgentKind::Named,
            AgentVisibility::Public,
            AgentOwnership::SelfOwned,
            AgentProfilePreset::PublicNamed,
            None,
            None,
        );
        identity.incarnation = 2;
        host.append_agent_identity(&identity)?;
        host.create_named_agent("foreign-owner", None).await?;
        let runtime = host
            .activate_agent(owner, RuntimeActivationReason::AgentLifecycle)
            .await?;
        crate::runtime::tests::support::persist_timer_creation_for_restart(
            &runtime,
            &startup_timer_fixture(
                "timer-work-scope-owner",
                owner,
                TimerStatus::Active,
                None,
                Some(Utc::now() + chrono::Duration::hours(1)),
            ),
        )
        .await?;
        let work = runtime
            .create_work_item(
                "scope test objective".into(),
                Some(WorkItemPlanStatus::Ready),
                None,
                Vec::new(),
            )
            .await?;
        // A live Task supplies a mandatory Work root without making the Work
        // item the current focus, whose ownership is enforced by SQLite.
        crate::runtime::tests::support::persist_task_transition(
            &runtime,
            &TaskRecord {
                id: "task-work-scope-owner".into(),
                agent_id: owner.into(),
                kind: TaskKind::CommandTask,
                status: TaskStatus::Running,
                created_at: Utc::now(),
                updated_at: Utc::now(),
                parent_message_id: None,
                work_item_id: Some(work.id.clone()),
                summary: None,
                detail: None,
                recovery: None,
            },
            "startup_work_scope_fixture",
        )
        .await?;
        assert_eq!(runtime.instance_incarnation(), 2);
        drop(runtime);
        let config = host.config().as_ref().clone();
        host.shutdown().await?;
        drop(host);
        {
            let db = rusqlite::Connection::open(config.runtime_db_path())?;
            assert_eq!(
                db.execute(
                    &format!("UPDATE work_items SET revision=revision+1, {mutation} WHERE work_item_id=?1"),
                    [&work.id],
                )?,
                1
            );
        }

        let host = RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("done")))?;
        let observation = StartupObservation::with_id("startup_work_scope_mismatch".into());
        host.begin_quarantine_report(&observation).await;
        let error = host
            .recover_startup_observed(&observation)
            .await
            .expect_err("unattributed Work conflict must stay fatal");
        assert!(format!("{error:#}").contains(expected), "{error:#}");
        assert!(AgentRecoveryConstructorQuarantine::from_error(&error).is_none());
        let (entries, omitted) = host.quarantined_agent_activity().await;
        assert!(entries.is_empty());
        assert_eq!(omitted, 0);
        host.shutdown().await?;
    }
    Ok(())
}

#[tokio::test]
async fn malformed_pending_message_is_not_a_constructor_quarantine() -> anyhow::Result<()> {
    use crate::runtime::resident_input_evidence::InputEvidenceScope;
    use crate::runtime::tests::support::persist_native_queue_fixture;
    use crate::runtime_db::{
        evidence::append_message_tx,
        input_evidence_snapshot::{register_committed_input_evidence_tx, CanonicalInputEvidence},
    };
    use crate::types::{
        AuthorityClass, MessageBody, MessageEnvelope, MessageKind, MessageOrigin, Priority,
        QueueEntryRecord, QueueEntryStatus,
    };

    let (_home, host) = canonical_test_host();
    let owner = "pending-message-owner";
    seed_observed_startup_owner(&host, owner).await;
    let scope = InputEvidenceScope {
        agent_id: owner.into(),
        identity_incarnation: host.active_agent_identity(owner)?.incarnation,
    };
    let runtime = host
        .activate_agent(owner, RuntimeActivationReason::AgentLifecycle)
        .await?;
    let config = host.config().as_ref().clone();
    let (malformed, following) = {
        let mut db = rusqlite::Connection::open(config.runtime_db_path())?;
        let tx = db.transaction()?;
        let make_prompt = |priority, text: &str| {
            MessageEnvelope::new(
                owner,
                MessageKind::OperatorPrompt,
                MessageOrigin::Operator {
                    actor_id: None,
                    actor_display_name: None,
                },
                AuthorityClass::OperatorInstruction,
                priority,
                MessageBody::Text { text: text.into() },
            )
        };
        let (malformed, _) =
            append_message_tx(&tx, &make_prompt(Priority::Next, "pending input fixture"))?;
        let (following, _) = append_message_tx(
            &tx,
            &make_prompt(Priority::Normal, "healthy following input"),
        )?;
        register_committed_input_evidence_tx(
            &tx,
            &scope,
            &[
                CanonicalInputEvidence::Message(malformed.clone()),
                CanonicalInputEvidence::Message(following.clone()),
            ],
        )?;
        tx.commit()?;
        (malformed, following)
    };
    for message in [&malformed, &following] {
        persist_native_queue_fixture(
            &runtime,
            QueueEntryRecord {
                message_id: message.id.clone(),
                agent_id: owner.into(),
                priority: message.priority.clone(),
                status: QueueEntryStatus::Queued,
                created_at: message.created_at,
                updated_at: message.created_at,
            },
        )
        .await;
    }
    host.shutdown().await?;
    drop(runtime);
    drop(host);
    {
        let db = rusqlite::Connection::open(config.runtime_db_path())?;
        assert_eq!(
            db.execute(
                "UPDATE messages SET payload_json='{}' WHERE agent_id=?1 AND message_id=?2",
                rusqlite::params![owner, malformed.id],
            )?,
            1
        );
    }
    let (malformed, following) = (malformed.id, following.id);
    let host = RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("done")))?;
    let observation = StartupObservation::with_id("startup_bad_pending_message".into());
    host.begin_quarantine_report(&observation).await;
    let (_, dispatch) = host.recover_startup_deferred_observed(&observation).await?;
    let runtime = host
        .try_get_loaded_runtime(owner)
        .await
        .expect("queued corruption must not prevent startup");
    let db = host.runtime_db();
    assert_eq!(
        db.queue_entries().latest(&malformed)?.unwrap().status,
        QueueEntryStatus::Queued
    );
    assert!(db
        .queue_dispositions(owner, &Default::default())?
        .unwrap()
        .entries
        .is_empty());
    let (entries, omitted) = host.quarantined_agent_activity().await;
    assert!(entries.is_empty());
    assert_eq!(omitted, 0);
    dispatch.release();
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        while db.queue_entries().latest(&following)?.unwrap().status != QueueEntryStatus::Processed
        {
            if let Some(failure) = runtime.agent_state().await?.last_runtime_failure {
                anyhow::bail!("runtime stopped after release: {}", failure.summary);
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        Ok::<(), anyhow::Error>(())
    })
    .await
    .map_err(|error| {
        anyhow::anyhow!(
            "{error}; head={:?}, tail={:?}, recent events={:?}",
            db.queue_entries().latest(&malformed),
            db.queue_entries().latest(&following),
            runtime.storage().read_recent_events(8),
        )
    })??;
    assert_eq!(
        db.queue_entries().latest(&malformed)?.unwrap().status,
        QueueEntryStatus::Quarantined
    );
    let page = db.queue_dispositions(owner, &Default::default())?.unwrap();
    assert_eq!(page.entries.len(), 1);
    assert_eq!(page.entries[0].decision.message_id, malformed);
    assert_eq!(
        page.entries[0].decision.reason_code,
        holon_domain::QueueDispositionReason::SourceInvalidPayload
    );
    assert!(page.entries[0].acknowledged_at.is_none());
    host.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn uncertified_constructor_preparation_failure_stays_fatal() -> anyhow::Result<()> {
    let (_home, host) = canonical_test_host();
    for id in ["a-healthy", "b-uncertified"] {
        seed_observed_startup_owner(&host, id).await;
    }
    let host = restart_fixture_host(host).await;
    let incarnation = host.active_agent_identity("b-uncertified")?.incarnation;
    host.inner.test_constructor_outcomes.lock().unwrap().insert(
        "b-uncertified".into(),
        crate::runtime_db::input_evidence_snapshot::InputEvidenceSnapshotError::needs_preparation_unscoped(
            "unattributed preparation requirement",
        )
        .into(),
    );
    let observation = StartupObservation::with_id("startup_uncertified_fatal".into());
    host.begin_quarantine_report(&observation).await;
    let result = host.recover_startup_observed(&observation).await;
    // A preparation requirement without a certified agent-local claim is
    // not eligible for the bulkhead: the failure stays fatal and takes the
    // whole startup down with it (#4976).
    assert!(result.is_err(), "{result:?}");
    assert!(
        !host
            .agent_is_quarantined("b-uncertified", incarnation)
            .await
    );
    host.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn pre_server_default_constructor_deferral_requires_every_proof() -> anyhow::Result<()> {
    use crate::runtime::AgentRecoveryConstructorQuarantine;
    use crate::runtime_db::input_evidence_snapshot::ConstructorQuarantineSource;
    use crate::runtime_db::persistence::{
        mark_persistence_failure, PersistenceCertainty, PersistenceFailurePhase,
    };

    let (_home, host) = canonical_test_host();
    let default = host.config().default_agent_id.clone();
    let active = host.active_agent_identity(&default)?;
    let claim = |agent_id: &str, kind| {
        anyhow::Error::new(AgentRecoveryConstructorQuarantine {
            agent_id: agent_id.into(),
            incarnation: active.incarnation,
            kind,
        })
    };
    let strict = ConstructorQuarantineSource::StrictInputEvidenceReferenceMissing;
    let rolled_back = |error| {
        mark_persistence_failure(
            error,
            PersistenceCertainty::DefinitelyNotCommitted,
            PersistenceFailurePhase::Callback,
            None,
        )
    };
    let certified = rolled_back(claim(&default, strict));
    let indeterminate = mark_persistence_failure(
        claim(&default, strict),
        PersistenceCertainty::Indeterminate,
        PersistenceFailurePhase::Commit,
        None,
    );
    assert!(
        RuntimeHost::deferrable_default_constructor_failure(&default, &certified, || Ok(Some(
            active.clone()
        )),)
        .is_some()
    );

    let mut different_incarnation = active.clone();
    different_incarnation.incarnation += 1;
    let mut deleting = active.clone();
    deleting.status = AgentRegistryStatus::Deleting;
    for (label, error, readback) in [
        (
            "incarnation changed",
            &certified,
            Ok(Some(different_incarnation)),
        ),
        ("not active", &certified, Ok(Some(deleting))),
        ("identity missing", &certified, Ok(None)),
        (
            "identity read failed",
            &certified,
            Err(anyhow!("read failed")),
        ),
    ] {
        assert!(
            RuntimeHost::deferrable_default_constructor_failure(&default, error, || readback)
                .is_none(),
            "{label} must remain fatal",
        );
    }

    let uncertified = rolled_back(anyhow!("unattributed constructor failure"));
    let fallback = rolled_back(claim("fallback", strict));
    let untagged = claim(&default, strict);
    let provider_recovery = rolled_back(claim(
        &default,
        ConstructorQuarantineSource::ProviderRecoverySourceUnproven,
    ));
    for (label, error) in [
        ("uncertified", &uncertified),
        ("not the configured default", &fallback),
        ("uncertain commit", &indeterminate),
        ("no rollback proof", &untagged),
        ("provider recovery", &provider_recovery),
    ] {
        assert!(
            RuntimeHost::deferrable_default_constructor_failure(&default, error, || {
                panic!("{label} must fail before reading identity")
            })
            .is_none(),
            "{label} must remain fatal",
        );
    }
    host.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn strict_reference_missing_on_default_agent_keeps_daemon_serving() -> anyhow::Result<()> {
    use crate::runtime::resident_input_evidence::InputEvidenceScope;
    use crate::runtime_db::{
        evidence::append_message_tx,
        input_evidence_snapshot::{register_committed_input_evidence_tx, CanonicalInputEvidence},
        repositories::upsert_turn_record_tx,
    };
    use crate::types::{
        AuthorityClass, MessageBody, MessageEnvelope, MessageKind, MessageOrigin, Priority,
        TurnRecord, TurnTerminalKind, TurnTerminalSummary, TurnTriggerSummary,
    };

    let (_home, host) = canonical_test_host();
    let isolated = host.config().default_agent_id.clone();
    seed_observed_startup_owner(&host, "a-healthy").await;
    seed_observed_startup_owner(&host, &isolated).await;
    let incarnation = host.active_agent_identity(&isolated)?.incarnation;
    let scope = InputEvidenceScope {
        agent_id: isolated.clone(),
        identity_incarnation: incarnation,
    };
    let source = MessageEnvelope::new(
        isolated.clone(),
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "original input".into(),
        },
    );
    let turn_id = "turn-strict-reference-default";
    host.runtime_db().transaction(|tx| {
        let (source, _) = append_message_tx(tx, &source)?;
        let mut turn = TurnRecord::new(&isolated, turn_id, 1);
        turn.trigger = Some(TurnTriggerSummary::from_message(&source));
        turn.input_message_ids = vec![source.id.clone()];
        turn.terminal = Some(TurnTerminalSummary {
            kind: TurnTerminalKind::Completed,
            reason: None,
            no_brief_reason: None,
            completed_at: chrono::Utc::now(),
            duration_ms: 1,
        });
        upsert_turn_record_tx(tx, &turn)?;
        register_committed_input_evidence_tx(
            tx,
            &scope,
            &[
                CanonicalInputEvidence::Message(source),
                CanonicalInputEvidence::Turn(turn),
            ],
        )?;
        Ok(())
    })?;
    host.runtime_db().connection()?.execute(
        "DELETE FROM messages WHERE agent_id=?1 AND evidence_id=?2",
        rusqlite::params![isolated, source.id],
    )?;

    let config = host.config().as_ref().clone();
    host.shutdown().await?;
    drop(host);
    {
        // Offline preparation must reject the very same certified failure,
        // even though daemon startup may defer it to default_activation.
        let lease =
            crate::runtime_db::RuntimeDbLock::try_lock(config.runtime_db_maintenance_lock_path())?;
        let error = RuntimeHost::prepare_runtime_storage_with_maintenance_lease(&config, &lease)
            .expect_err("strict preparation must not defer constructor isolation");
        let failure = error
            .downcast_ref::<crate::runtime::AgentRecoveryConstructorQuarantine>()
            .expect("strict preparation must return the certified constructor failure");
        assert_eq!(failure.agent_id, isolated);
        assert_eq!(failure.incarnation, incarnation);
        assert_eq!(
            failure.kind,
            crate::runtime_db::input_evidence_snapshot::ConstructorQuarantineSource::StrictInputEvidenceReferenceMissing,
        );
        assert_eq!(
            crate::runtime_db::persistence_certainty(&error),
            Some(crate::runtime_db::PersistenceCertainty::DefinitelyNotCommitted),
        );
    }
    let host = RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("done")))?;
    let observation = StartupObservation::with_id("startup_default_strict_reference".into());
    host.begin_quarantine_report(&observation).await;
    let (_, dispatch) = host.recover_startup_deferred_observed(&observation).await?;
    // Unified default-agent semantics (#4976): a certified C-class failure
    // isolates the default agent too; the daemon and healthy peers keep
    // serving instead of taking the whole node down.
    assert!(host.try_get_loaded_runtime("a-healthy").await.is_some());
    assert!(host.try_get_loaded_runtime(&isolated).await.is_none());
    assert!(host.agent_is_quarantined(&isolated, incarnation).await);
    let (agents, omitted) = host.quarantined_agent_activity().await;
    assert_eq!(omitted, 0);
    assert_eq!(agents.as_slice().len(), 1);
    assert_eq!(agents[0].agent_id, isolated);
    assert_eq!(
        agents[0].reason,
        holon_client::wire::RuntimeActivityQuarantineReason::BootstrapStateInconsistent
    );
    assert_eq!(
        agents[0].detail_code,
        Some(
            holon_client::wire::RuntimeActivityQuarantineDetailCode::InputEvidenceReferenceMissing
        )
    );
    dispatch.release();
    host.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn provider_recovery_deep_legacy_history_survives_two_cold_starts() -> anyhow::Result<()> {
    const CHILD_TEST: &str = "HOLON_PROVIDER_RECOVERY_STARTUP_CHILD_TEST";
    let thread = std::thread::current();
    let test_name = thread.name().expect("named libtest thread");
    if std::env::var(CHILD_TEST).as_deref() != Ok(test_name) {
        // Tracing callsite interest is process-global. Capture both async and
        // blocking startup logs without changing other tests' subscribers.
        let output = std::process::Command::new(std::env::current_exe()?)
            .args([test_name, "--exact", "--nocapture", "--test-threads=1"])
            .env(CHILD_TEST, test_name)
            .output()?;
        anyhow::ensure!(
            output.status.success(),
            "isolated {test_name} failed:\n{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
        return Ok(());
    }

    use crate::runtime::resident_input_evidence::ExecutionSourceCoverage;
    use crate::runtime_db::{
        evidence::append_message_tx,
        repositories::{upsert_queue_entry_tx, upsert_turn_record_tx, upsert_wait_condition_tx},
    };
    use crate::types::{
        AdmissionContext, MessageDeliverySurface, QueueEntryRecord, QueueEntryStatus, TurnRecord,
        TurnTerminalKind, TurnTerminalSummary, TurnTriggerSummary, WaitConditionKind,
        WaitConditionRecord, WaitConditionStatus, WakeSource,
    };

    struct LogWriter(Arc<Mutex<Vec<u8>>>);
    impl std::io::Write for LogWriter {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    let (_home, host) = canonical_test_host();
    let agent_id = "legacy-recovery";
    // The restart task seeded by the shared fixture can bind to the current
    // execution before shutdown; the schema rewind does not recreate its evidence.
    host.create_named_agent(agent_id, None).await?;
    let incarnation = host.active_agent_identity(agent_id)?.incarnation;
    let runtime = host
        .activate_agent(agent_id, RuntimeActivationReason::AgentLifecycle)
        .await?;
    let mut branches = Vec::new();
    for (prefix, hops, mismatches) in [("deep", 65, 8), ("gap-a", 2, 0), ("gap-b", 2, 0)] {
        let work = runtime
            .create_work_item(prefix.into(), None, None, Vec::new())
            .await?;
        branches.push((prefix, hops, mismatches, work));
    }
    let config = host.config().as_ref().clone();
    host.shutdown().await?;
    drop(runtime);
    drop(host);

    let mut connection = rusqlite::Connection::open(config.runtime_db_path())?;
    let tx = connection.transaction()?;
    assert_eq!(
        tx.query_row(
            "SELECT COUNT(*) FROM tasks WHERE owner_agent_id = ?1",
            [agent_id],
            |row| row.get::<_, i64>(0),
        )?,
        0,
        "provider history fixture must not seed tasks before rewinding to v125"
    );
    crate::runtime_db::migrations::rewind_to_v125_schema_for_test(&tx)?;
    tx.execute_batch(
        "DELETE FROM schema_migrations WHERE version > 125;
         PRAGMA user_version = 125;",
    )?;
    {
        for (prefix, hops, mismatches, work) in branches {
            let mut source: Option<(String, String)> = None;
            for hop in 0..=hops {
                let mut message = if let Some((source_id, source_turn)) = &source {
                    let mut recovery = MessageEnvelope::new(
                        agent_id,
                        MessageKind::InternalFollowup,
                        MessageOrigin::System {
                            subsystem: "model_lineage_recovery".into(),
                        },
                        AuthorityClass::RuntimeInstruction,
                        Priority::Next,
                        MessageBody::Text {
                            text: "legacy fallback".into(),
                        },
                    )
                    .with_admission(
                        MessageDeliverySurface::RuntimeSystem,
                        AdmissionContext::RuntimeOwned,
                    );
                    recovery.causation_id = Some(source_id.clone());
                    recovery
                        .source_refs
                        .insert("source_message_id".into(), source_id.clone());
                    recovery
                        .source_refs
                        .insert("source_turn_id".into(), source_turn.clone());
                    recovery.metadata = Some(serde_json::json!({"provider_recovery": {
                        "fallback_model_ref": "anthropic/claude-sonnet-4-6",
                        "source_message_id": source_id, "source_turn_id": source_turn,
                        "source_terminal_kind": if hop > hops - mismatches {
                            "provider_failed_needs_recovery"
                        } else {
                            "deferred_to_fallback"
                        },
                        "source_round": 1
                    }}));
                    recovery
                } else {
                    MessageEnvelope::new(
                        agent_id,
                        MessageKind::OperatorPrompt,
                        MessageOrigin::Operator {
                            actor_id: None,
                            actor_display_name: None,
                        },
                        AuthorityClass::OperatorInstruction,
                        Priority::Normal,
                        MessageBody::Text {
                            text: "legacy original".into(),
                        },
                    )
                };
                let turn_id = format!("legacy-turn-{prefix}-{hop}");
                message.id = format!("legacy-msg-{prefix}-{hop}");
                message.turn_id = (hop < hops).then(|| turn_id.clone());
                let (message, inserted) = append_message_tx(&tx, &message)?;
                assert!(inserted);
                if hop == hops {
                    // Persistent, unresolved Work keeps each tail in the
                    // strong bootstrap closure on both cold starts.
                    let wait_id = format!("legacy-wait-{prefix}");
                    upsert_wait_condition_tx(
                        &tx,
                        &WaitConditionRecord {
                            id: wait_id.clone(),
                            agent_id: agent_id.into(),
                            work_item_id: Some(work.id.clone()),
                            status: WaitConditionStatus::Triggered,
                            kind: WaitConditionKind::External,
                            source: None,
                            subject_ref: None,
                            waiting_for: "legacy wake".into(),
                            wake_sources: vec![WakeSource::SystemTick],
                            continuation: None,
                            created_at: message.created_at,
                            updated_at: message.created_at,
                            expires_at: None,
                            resolved_at: None,
                            cancelled_at: None,
                            turn_id: None,
                            trigger_message_id: Some(message.id.clone()),
                            triggered_at: Some(message.created_at),
                        },
                    )?;
                    // This fixture writes pre-runtime rows directly. v125
                    // already had the namespaced Work ownership columns.
                    assert_eq!(
                        tx.execute(
                            "UPDATE wait_conditions
                             SET identity_incarnation=?1, work_publication_revision=1
                             WHERE wait_condition_id=?2",
                            rusqlite::params![incarnation, wait_id],
                        )?,
                        1
                    );
                    upsert_queue_entry_tx(
                        &tx,
                        &QueueEntryRecord {
                            message_id: message.id,
                            agent_id: agent_id.into(),
                            priority: message.priority,
                            status: QueueEntryStatus::Queued,
                            created_at: message.created_at,
                            updated_at: message.created_at,
                        },
                    )?;
                    continue;
                }
                let mut turn = TurnRecord::new(agent_id, &turn_id, hop as u64 + 1);
                turn.trigger = Some(TurnTriggerSummary::from_message(&message));
                turn.input_message_ids = vec![message.id.clone()];
                turn.terminal = Some(TurnTerminalSummary {
                    kind: TurnTerminalKind::DeferredToFallback,
                    reason: None,
                    no_brief_reason: None,
                    completed_at: Utc::now(),
                    duration_ms: 1,
                });
                upsert_turn_record_tx(&tx, &turn)?;
                source = Some((message.id, turn_id));
            }
        }
        assert_eq!(
            tx.execute(
                "DELETE FROM conversation_input_assignments WHERE agent_id = ?1
                 AND message_id IN ('legacy-msg-gap-a-0', 'legacy-msg-gap-b-0')",
                [agent_id],
            )?,
            2
        );
        // v125 recorded writer qualification separately from the canonical
        // bodies. Freeze the actual persisted payloads and assignments,
        // including the queued tail and the two intentional assignment gaps.
        let mut statement = tx.prepare(
            "WITH legacy(family, id, payload, hash, seq, turn_index, created_at,
                         owner_kind, owner_id, related_turn_id) AS (
                SELECT 'message', m.evidence_id, m.payload_json, m.content_hash,
                       m.message_seq, NULL, m.created_at, NULL, NULL, a.turn_id
                FROM messages m LEFT JOIN conversation_input_assignments a
                  ON a.agent_id=m.agent_id AND a.message_id=m.evidence_id
                WHERE m.agent_id=?1 AND m.evidence_id GLOB 'legacy-msg-*'
                UNION ALL
                SELECT 'turn', turn_id, payload_json, NULL, NULL, turn_index,
                       created_at, owner_kind, owner_id, NULL
                FROM turn_records WHERE agent_id=?1 AND turn_id GLOB 'legacy-turn-*'
             )
             SELECT family, id, payload, json_object(
                'content_hash', hash, 'sequence', seq, 'turn_index', turn_index,
                'created_at', created_at, 'owner_kind', owner_kind, 'owner_id', owner_id,
                'revision_marker', 'canonical_body',
                'payload_bytes', length(CAST(payload AS BLOB)),
                'related_turn_id', related_turn_id
             ) FROM legacy",
        )?;
        let digest = |payload: &str| {
            holon_storage::evidence::content_hash(payload)
                .strip_prefix("sha256:")
                .expect("canonical hash prefix")
                .to_owned()
        };
        let mut rows = statement.query([agent_id])?;
        while let Some(row) = rows.next()? {
            let family = row.get_ref(0)?.as_str()?;
            let id = row.get_ref(1)?.as_str()?;
            tx.execute(
                "INSERT INTO input_evidence_current
                 (agent_id, identity_incarnation, family, record_id, revision,
                  content_digest, fingerprint_json, availability, qualification)
                 VALUES (?1, ?2, ?3, ?4, 1, ?5, ?6, 'present', 'committed_writer')",
                rusqlite::params![
                    agent_id,
                    incarnation,
                    family,
                    id,
                    digest(row.get_ref(2)?.as_str()?),
                    row.get_ref(3)?.as_str()?,
                ],
            )?;
            if family == "message" {
                let metadata = serde_json::to_string(&ExecutionSourceCoverage {
                    source_message_id: id.to_owned(),
                    revision: 1,
                    allocation_highwater: 0,
                    attempts: Default::default(),
                })?;
                tx.execute(
                    "INSERT INTO input_evidence_execution_current_sources
                     (agent_id, identity_incarnation, source_message_id, revision,
                      metadata_json, content_digest)
                     VALUES (?1, ?2, ?3, 1, ?4, ?5)",
                    rusqlite::params![agent_id, incarnation, id, metadata, digest(&metadata)],
                )?;
            }
        }
    }

    let history = |connection: &rusqlite::Connection| {
        [
            "SELECT json_array(message_id, payload_json, content_hash) FROM messages
                 WHERE agent_id=?1 AND message_id GLOB 'legacy-msg-*' ORDER BY message_id",
            "SELECT json_array(turn_id, payload_json) FROM turn_records
                 WHERE agent_id=?1 AND turn_id GLOB 'legacy-turn-*' ORDER BY turn_id",
            "SELECT json_array(message_id, turn_id) FROM conversation_input_assignments
                 WHERE agent_id=?1 AND message_id GLOB 'legacy-msg-*' ORDER BY message_id",
        ]
        .into_iter()
        .map(|sql| {
            let mut statement = connection.prepare(sql)?;
            let rows = statement
                .query_map([agent_id], |row| row.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
        .collect::<anyhow::Result<Vec<_>>>()
    };
    let before = history(&tx)?;
    assert_eq!(
        before.iter().map(Vec::len).collect::<Vec<_>>(),
        [72, 69, 67]
    );
    tx.commit()?;
    drop(connection);
    let mut host = RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("unused")))?;
    let output = Arc::new(Mutex::new(Vec::new()));
    let writer = output.clone();
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_writer(move || LogWriter(writer.clone()))
        .finish();
    tracing::subscriber::set_global_default(subscriber)?;
    for iteration in 0..2 {
        let observation = StartupObservation::new();
        host.begin_quarantine_report(&observation).await;
        let (_, _dispatch) = host.recover_startup_deferred_observed(&observation).await?;
        let captured = String::from_utf8(std::mem::take(&mut *output.lock().unwrap()))?;
        assert!(
            captured.lines().any(|line| {
                line.contains("startup agent recovery summary") && line.contains("outcome=\"ok\"")
            }),
            "{captured}"
        );
        for id in ["legacy-msg-gap-a-1", "legacy-msg-gap-b-1"] {
            assert!(
                captured.lines().any(|line| {
                    line.contains(&format!("recovery_message_id={id} "))
                        && line.contains("reason=\"unproven_source\"")
                        && line.contains("disposition=\"not_followed\"")
                }),
                "startup did not report the truncated historical branch {id}:\n{captured}"
            );
        }
        for hop in 58..=65 {
            let id = format!("recovery_message_id=legacy-msg-deep-{hop} ");
            assert!(
                captured.lines().any(|line| {
                    line.contains(&id) && line.contains("reason=\"durable_terminal_selected\"")
                }),
                "startup did not select the durable terminal for {id}:\n{captured}"
            );
        }
        assert!(
            !captured
                .lines()
                .any(|line| line.contains("ERROR") && line.contains(agent_id)),
            "{captured}"
        );
        assert!(host.try_get_loaded_runtime(agent_id).await.is_some());
        assert!(!host.agent_is_quarantined(agent_id, incarnation).await);
        assert_eq!(host.runtime_db().transaction(|tx| history(tx))?, before);
        if iteration == 0 {
            // Restart without releasing dispatch, so these exact inputs are
            // observed at startup again rather than consumed by the provider.
            host = restart_fixture_host(host).await;
        }
    }
    host.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn provider_recovery_constructor_quarantine_does_not_hide_shared_storage_failure(
) -> anyhow::Result<()> {
    for (block_open, expected_error) in [
        (true, "opening runtime db"),
        (false, "newer than this binary supports"),
    ] {
        let (home, host) = canonical_test_host();
        let mut config = host.config().as_ref().clone();
        host.shutdown().await?;
        drop(host);
        if block_open {
            config.data_dir = home.path().join("unopenable");
            std::fs::create_dir_all(config.runtime_db_path())?;
        } else {
            let connection = rusqlite::Connection::open(config.runtime_db_path())?;
            connection.execute(
                "INSERT INTO schema_migrations(version, name, applied_at)
                 SELECT MAX(version) + 1, 'unsupported_fixture_schema', ?1 FROM schema_migrations",
                [Utc::now().to_rfc3339()],
            )?;
        }
        let Err(error) =
            RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("unused")))
        else {
            anyhow::bail!("shared runtime database failure was not fatal: {expected_error}");
        };
        assert!(format!("{error:#}").contains(expected_error), "{error:#}");
    }
    Ok(())
}

#[tokio::test]
async fn quarantine_default_first_activation_binds_first_and_unknown_failure_aborts_startup() {
    for (isolated, already_isolated) in [(true, false), (true, true), (false, false)] {
        let (_home, host) = canonical_test_host();
        let agent_id = host.config().default_agent_id.clone();
        let previous = StartupObservation::with_id("startup_previous_default".into());
        host.begin_quarantine_report(&previous).await;
        host.publish_quarantine_report().await;
        let host = restart_fixture_host(host).await;
        let observation = StartupObservation::with_id("startup_synthetic_default".into());
        host.begin_quarantine_report(&observation).await;
        host.recover_startup_observed(&observation).await.unwrap();
        assert!(host.try_get_loaded_runtime(&agent_id).await.is_none());
        let bind_observed = Arc::new(AtomicBool::new(false));
        let observation = observation.with_test_hook({
            let bind_observed = bind_observed.clone();
            Arc::new(move |_, phase| {
                if phase == "bind" {
                    bind_observed.store(true, Ordering::SeqCst);
                }
                Box::pin(async { Ok(()) })
            })
        });
        if isolated {
            reject_constructor(&host, &agent_id);
            if already_isolated {
                let error = host.default_runtime().await.err().unwrap();
                assert!(error.downcast_ref::<AgentQuarantined>().is_some());
            }
        } else {
            host.inner.test_constructor_outcomes.lock().unwrap().insert(
                agent_id.clone(),
                anyhow!("synthetic unclassified constructor failure"),
            );
        }
        // #4713 listen-first: the listener binds before default-agent
        // preparation, so binding itself always succeeds.
        let listener = host
            .bind_primary_listener_for_serve(&observation, "127.0.0.1:0")
            .await
            .expect("listen-first bind must not wait for default activation");
        assert!(bind_observed.load(Ordering::SeqCst));
        let default_activation = host
            .prepare_default_runtime_for_serve_observed(&observation)
            .await;
        if isolated {
            default_activation.expect("certified local failure must not abort startup after bind");
            host.publish_quarantine_report().await;
        } else {
            assert!(default_activation
                .err()
                .expect("unclassified failure must abort startup after bind")
                .to_string()
                .contains("unclassified"));
        }
        let report = serde_json::to_value(read_quarantine_report(host.config().as_ref())).unwrap();
        assert_eq!(report["status"], "available", "{report}");
        let entries = report["summary"]["current"]["entries"].as_array().unwrap();
        if isolated {
            assert!(listener.local_addr().unwrap().ip().is_loopback());
            assert_eq!(
                report["summary"]["current"]["startup_id"],
                observation.startup_id
            );
            assert_eq!(entries.len(), 1);
            assert_eq!(entries[0]["agent_id"], agent_id);
        } else {
            assert_eq!(
                report["summary"]["current"]["startup_id"],
                previous.startup_id
            );
            assert!(entries.is_empty());
        }
        drop(listener);
        assert!(host.try_get_loaded_runtime(&agent_id).await.is_none());
        host.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn quarantine_retries_only_on_demand_and_serializes_concurrent_requests() {
    let (_home, host) = canonical_test_host();
    let deadline = Duration::from_secs(15);
    let agent_id = host.config().default_agent_id.clone();
    let incarnation = host.active_agent_identity(&agent_id).unwrap().incarnation;
    let demand = RuntimeActivationReason::OperatorControl;
    reject_constructor(&host, &agent_id);
    let error = host.activate_agent(&agent_id, demand).await.err().unwrap();
    assert!(error.downcast_ref::<AgentQuarantined>().is_some());

    reject_constructor(&host, &agent_id);
    let generation = host.inner.runtimes.read().await.next_generation;
    let error = host.activate_agent(&agent_id, demand).await.err().unwrap();
    assert!(error.downcast_ref::<AgentQuarantined>().is_some());
    assert_eq!(host.inner.runtimes.read().await.next_generation, generation);

    // Backdate only the synthetic host admission record, not the storage fixture.
    async fn expire(host: &RuntimeHost, agent_id: &str, incarnation: u64) {
        let mut registry = host.inner.runtimes.write().await;
        let generation = registry.next_generation - 1;
        registry.quarantines.record(
            agent_id,
            incarnation,
            generation,
            crate::daemon::QuarantineStage::StorageConstructor,
            crate::daemon::QuarantineReason::ProjectionChanged,
            None,
            tokio::time::Instant::now() - Duration::from_secs(15),
        );
    }
    expire(&host, &agent_id, incarnation).await;
    let error = host
        .activate_agent(&agent_id, RuntimeActivationReason::SchedulerDispatch)
        .await
        .err()
        .unwrap();
    assert!(error.downcast_ref::<AgentQuarantined>().is_some());

    let (first, second) = tokio::time::timeout(deadline, async {
        tokio::join!(
            host.activate_agent(&agent_id, demand),
            host.activate_agent(&agent_id, demand),
        )
    })
    .await
    .expect("concurrent requests did not settle after the synthetic rejection");
    for result in [first, second] {
        assert!(result
            .err()
            .unwrap()
            .downcast_ref::<AgentQuarantined>()
            .is_some());
    }
    assert_eq!(
        host.inner.runtimes.read().await.next_generation,
        generation + 1
    );
    assert!(host.try_get_loaded_runtime(&agent_id).await.is_none());

    expire(&host, &agent_id, incarnation).await;
    tokio::time::timeout(deadline, host.drain_runtime_operations())
        .await
        .expect("previous activation requests did not drain");
    // The default agent bypasses bootstrap readiness. Hold the handoff lock
    // to prevent the admitted retry from reaching construction.
    let handoff = host.inner.bootstrap_handoff_lock.lock().await;
    let activation_host = host.clone();
    let activation_id = agent_id.clone();
    let activation =
        tokio::spawn(async move { activation_host.activate_agent(&activation_id, demand).await });
    wait_for_runtime_operation_admission(&host, 1).await;
    activation.abort();
    assert!(activation.await.err().unwrap().is_cancelled());
    tokio::time::timeout(deadline, host.drain_runtime_operations())
        .await
        .expect("cancelled activation did not drain with the handoff held");
    drop(handoff);
    assert_eq!(
        host.inner.runtimes.read().await.next_generation,
        generation + 1
    );

    let error = host
        .activate_agent_observed_for_incarnation(
            &agent_id,
            RuntimeActivationReason::ExternalIngress,
            None,
            Some(incarnation + 1),
        )
        .await
        .err()
        .unwrap();
    assert!(error.downcast_ref::<RuntimeError>().is_some());
    assert_eq!(
        host.inner.runtimes.read().await.next_generation,
        generation + 1
    );

    let (first, second) = tokio::time::timeout(deadline, async {
        tokio::join!(
            host.activate_agent(&agent_id, demand),
            host.activate_agent(&agent_id, demand),
        )
    })
    .await
    .expect("concurrent requests did not settle after successful construction");
    let first = first.unwrap();
    let second = second.unwrap();
    tokio::time::timeout(deadline, async {
        first.wait_for_bootstrap().await.unwrap();
        second.wait_for_bootstrap().await.unwrap();
    })
    .await
    .expect("installed runtime did not finish bootstrap");
    assert_eq!(
        host.inner.runtimes.read().await.next_generation,
        generation + 2
    );
    assert!(!host.agent_is_quarantined(&agent_id, incarnation).await);
    tokio::time::timeout(deadline, host.shutdown())
        .await
        .expect("host did not shut down")
        .unwrap();
}

fn local_missing_start_hook(
    agent_id: &str,
    incarnation: u64,
) -> Arc<crate::startup::StartupTestHook> {
    let agent_id = agent_id.to_owned();
    Arc::new(move |observation, phase| {
        let agent_id = agent_id.clone();
        Box::pin(async move {
            if phase == "runtime.bootstrap.tasks"
                && observation.agent_id.as_deref() == Some(agent_id.as_str())
            {
                return Err(crate::runtime::AgentLocalMissingStart {
                    agent_id,
                    incarnation,
                }
                .into());
            }
            Ok(())
        })
    })
}

#[tokio::test]
async fn quarantine_startup_recovery_isolates_certified_local_missing_start() {
    let (_home, host) = canonical_test_host();
    for id in ["a-healthy", "b-local-missing", "c-healthy"] {
        seed_observed_startup_owner(&host, id).await;
    }
    let isolated = "b-local-missing";
    let incarnation = host.active_agent_identity(isolated).unwrap().incarnation;
    let host = restart_fixture_host(host).await;
    let observation = StartupObservation::with_id("startup_local_missing_start".into())
        .with_test_hook(local_missing_start_hook(isolated, incarnation));
    host.begin_quarantine_report(&observation).await;
    host.recover_startup_observed(&observation).await.unwrap();
    for id in ["a-healthy", "c-healthy"] {
        assert!(host.try_get_loaded_runtime(id).await.is_some(), "{id}");
    }
    assert!(host.try_get_loaded_runtime(isolated).await.is_none());
    assert!(host.agent_is_quarantined(isolated, incarnation).await);
    let report = serde_json::to_value(read_quarantine_report(host.config().as_ref())).unwrap();
    assert_eq!(
        report["summary"]["current"]["entries"][0]["stage"],
        "startup_recovery"
    );
    assert_eq!(
        report["summary"]["current"]["entries"][0]["reason"],
        "dispatch_memory_missing_start"
    );
    // A non-compliant activation still sees isolation and never retries.
    let generation = host.inner.runtimes.read().await.next_generation;
    let error = host
        .activate_agent(isolated, RuntimeActivationReason::SchedulerDispatch)
        .await
        .err()
        .unwrap();
    assert!(error.downcast_ref::<AgentQuarantined>().is_some());
    assert_eq!(host.inner.runtimes.read().await.next_generation, generation);
    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn quarantine_default_certified_local_missing_start_can_bind() {
    let (_home, host) = canonical_test_host();
    let agent_id = host.config().default_agent_id.clone();
    let incarnation = host.active_agent_identity(&agent_id).unwrap().incarnation;
    let host = restart_fixture_host(host).await;
    let observation = StartupObservation::with_id("startup_default_local_missing".into())
        .with_test_hook(local_missing_start_hook(&agent_id, incarnation));
    host.begin_quarantine_report(&observation).await;
    let listener = host
        .bind_primary_listener_for_serve(&observation, "127.0.0.1:0")
        .await
        .expect("certified local failure must still bind the daemon");
    assert!(listener.local_addr().unwrap().ip().is_loopback());
    host.prepare_default_runtime_for_serve_observed(&observation)
        .await
        .expect("certified local failure must not abort startup after bind");
    assert!(host.agent_is_quarantined(&agent_id, incarnation).await);
    let report = serde_json::to_value(read_quarantine_report(host.config().as_ref())).unwrap();
    assert_eq!(
        report["summary"]["current"]["entries"][0]["stage"],
        "startup_recovery"
    );
    assert!(host.try_get_loaded_runtime(&agent_id).await.is_none());
    host.shutdown().await.unwrap();
}

// Non-bootstrap mode: no onboarding deadlock exists, so an unclassified
// activation or bootstrap-gate failure still aborts serve startup, now after
// the listen-first bind instead of before it (#4713).
#[tokio::test]
async fn quarantine_default_unclassified_bootstrap_failure_still_aborts_startup_after_bind() {
    let (_home, host) = canonical_test_host();
    let host = restart_fixture_host(host).await;
    let observation = StartupObservation::with_id("startup_default_unclassified".into())
        .with_test_hook(Arc::new(|_, phase| {
            Box::pin(async move {
                if phase == "runtime.bootstrap.tasks" {
                    anyhow::bail!("fixture unclassified bootstrap failure");
                }
                Ok(())
            })
        }));
    host.begin_quarantine_report(&observation).await;
    let listener = host
        .bind_primary_listener_for_serve(&observation, "127.0.0.1:0")
        .await
        .expect("listen-first bind must not wait for the default agent");
    let error = host
        .prepare_default_runtime_for_serve_observed(&observation)
        .await
        .err()
        .expect("unclassified bootstrap failure must abort startup after bind");
    assert!(error.to_string().contains("unclassified"), "{error:#}");
    drop(listener);
    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn bootstrap_recovered_default_owner_does_not_block_serve_bind() {
    let (_home, host) = canonical_test_host();
    let agent_id = host.config().default_agent_id.clone();
    // Seed durable startup-recovery ownership for the *default* agent, which
    // is the one activation path exempt from the pre-bind readiness gate.
    {
        let runtime = host.default_runtime().await.unwrap();
        crate::runtime::tests::support::persist_timer_creation_for_restart(
            &runtime,
            &startup_timer_fixture(
                "timer-bootstrap-default",
                &agent_id,
                TimerStatus::Active,
                None,
                Some(Utc::now() + chrono::Duration::hours(1)),
            ),
        )
        .await
        .unwrap();
        crate::runtime::tests::support::persist_task_transition(
            &runtime,
            &TaskRecord {
                id: "task-bootstrap-default".into(),
                agent_id: agent_id.clone(),
                kind: TaskKind::CommandTask,
                status: TaskStatus::Running,
                created_at: Utc::now(),
                updated_at: Utc::now(),
                parent_message_id: None,
                work_item_id: None,
                summary: None,
                detail: None,
                recovery: None,
            },
            "startup_original_task_fixture",
        )
        .await
        .unwrap();
        drop(runtime);
        host.unload_runtime(&agent_id).await;
    }
    let host = restart_fixture_host(host).await;
    host.inner
        .bootstrap_provider_active
        .store(true, std::sync::atomic::Ordering::Release);
    let observation = StartupObservation::with_id("startup_bootstrap_recovered_default".into());
    host.begin_quarantine_report(&observation).await;
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        host.recover_startup_observed(&observation),
    )
    .await
    .expect("startup recovery must not wait for bootstrap readiness before serve binds")
    .expect("startup recovery must succeed");
    assert!(
        host.try_get_loaded_runtime(&agent_id).await.is_some(),
        "recovered default owner stays activated while its gate is deferred"
    );
    let listener = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        host.bind_primary_listener_for_serve(&observation, "127.0.0.1:0"),
    )
    .await
    .expect("serve bind must not wait for the deferred default gate")
    .expect("bootstrap serve bind must succeed");
    assert!(listener.local_addr().unwrap().ip().is_loopback());
    // #4713: default-agent preparation runs after the listen-first bind; in
    // bootstrap mode it defers the blocking bootstrap-gate wait, so it must
    // not block either.
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        host.prepare_default_runtime_for_serve_observed(&observation),
    )
    .await
    .expect("default preparation must not wait for the deferred bootstrap gate")
    .expect("bootstrap default preparation must succeed");
    // Onboarding publishes the provider through the now-bound listener.
    host.inner
        .bootstrap_provider_active
        .store(false, std::sync::atomic::Ordering::Release);
    host.inner.bootstrap_ready_notify.notify_waiters();
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        let runtime = host.try_get_loaded_runtime(&agent_id).await.unwrap();
        runtime.wait_for_bootstrap().await.unwrap();
    })
    .await
    .expect("deferred default gate must resume once a provider is published");
    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn bootstrap_default_activation_does_not_block_serve_bind() {
    let (_home, host) = canonical_test_host();
    // Bootstrap mode with a durable Active default agent but no usable
    // provider: the default agent can only be released through onboarding,
    // which needs the HTTP listener bound here. #4713: activation runs after
    // the listen-first bind; only the blocking bootstrap-gate wait is
    // deferred.
    host.inner
        .bootstrap_provider_active
        .store(true, std::sync::atomic::Ordering::Release);
    let observation = StartupObservation::with_id("startup_bootstrap_bind".into());
    host.begin_quarantine_report(&observation).await;

    let listener = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        host.bind_primary_listener_for_serve(&observation, "127.0.0.1:0"),
    )
    .await
    .expect("serve bind must not wait for bootstrap default activation")
    .expect("bootstrap serve bind must succeed");
    assert!(listener.local_addr().unwrap().ip().is_loopback());
    assert!(
        host.bootstrap_mode_active(),
        "binding must not publish a provider by itself"
    );
    // #4713: default activation now runs after the bind and defers the
    // blocking bootstrap-gate wait to the published-provider path.
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        host.prepare_default_runtime_for_serve_observed(&observation),
    )
    .await
    .expect("default activation must not wait for the bootstrap gate after bind")
    .expect("bootstrap default activation must succeed");

    // Publishing a provider through onboarding releases the deferred
    // activation instead of dropping it.
    host.inner
        .bootstrap_provider_active
        .store(false, std::sync::atomic::Ordering::Release);
    host.inner.bootstrap_ready_notify.notify_waiters();
    let agent_id = host.config().default_agent_id.clone();
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            if let Some(runtime) = host.try_get_loaded_runtime(&agent_id).await {
                runtime.wait_for_bootstrap().await.unwrap();
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("deferred default activation must resume once a provider is published");
    host.shutdown().await.unwrap();
}

// Bootstrap mode defers only the bootstrap gate. Activation and construction
// failures still abort serve startup after the listen-first bind, so a
// broken default agent never silently serves (#4713).
#[tokio::test]
async fn bootstrap_mode_activation_failure_still_aborts_startup_after_bind() {
    let (_home, host) = canonical_test_host();
    host.inner
        .bootstrap_provider_active
        .store(true, std::sync::atomic::Ordering::Release);
    let agent_id = host.config().default_agent_id.clone();
    host.inner.test_constructor_outcomes.lock().unwrap().insert(
        agent_id,
        anyhow!("synthetic unclassified constructor failure"),
    );
    let observation = StartupObservation::with_id("startup_bootstrap_activation_failure".into());
    host.begin_quarantine_report(&observation).await;
    let listener = host
        .bind_primary_listener_for_serve(&observation, "127.0.0.1:0")
        .await
        .expect("listen-first bind must not wait for the default agent");
    let error = host
        .prepare_default_runtime_for_serve_observed(&observation)
        .await
        .err()
        .expect("bootstrap mode must still abort startup on an activation failure");
    assert!(error.to_string().contains("unclassified"), "{error:#}");
    drop(listener);
    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn offline_canonical_sqlite_edits_without_refreeze_activate_without_quarantine_and_run_followup_turn(
) {
    use crate::types::WorkItemPlanStatus;

    let (_home, host) = canonical_test_host();
    let config = host.config().as_ref().clone();
    let agent_id = config.default_agent_id.clone();

    let runtime = host.default_runtime().await.unwrap();
    let mut first_prompt = MessageEnvelope::new(
        agent_id.clone(),
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: Some("operator-4707".into()),
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "turn before offline sqlite edit".into(),
        },
    );
    first_prompt.id = "msg-4707-turn-1".into();
    runtime.enqueue(first_prompt).await.unwrap();
    wait_for_agent_inputs_settled(&runtime).await;

    let work = runtime
        .create_work_item(
            "initial work objective".into(),
            Some(WorkItemPlanStatus::Ready),
            None,
            Vec::new(),
        )
        .await
        .unwrap();
    let timer = runtime
        .schedule_timer(3_600_000, None, Some("initial timer instruction".into()))
        .await
        .unwrap();
    let turns = runtime.storage().read_recent_turns(1).unwrap();
    assert_eq!(turns.len(), 1);
    let first_turn_id = turns[0].turn_id.clone();

    drop(runtime);
    host.shutdown().await.unwrap();
    drop(host);

    // Offline canonical SQLite edits without running any refreeze helper.
    let db_path = config.runtime_db_path();
    {
        let connection = rusqlite::Connection::open(&db_path).unwrap();
        assert_eq!(
            connection
                .execute(
                    "UPDATE turn_records
                     SET payload_json = json_set(payload_json, '$.terminal.reason', 'offline-turn-edit')
                     WHERE turn_id = ?1",
                    [&first_turn_id],
                )
                .unwrap(),
            1
        );
        assert_eq!(
            connection
                .execute(
                    "UPDATE work_items
                     SET objective = 'offline-edited-work-objective',
                         payload_json = json_set(payload_json, '$.objective', 'offline-edited-work-objective')
                     WHERE work_item_id = ?1",
                    [&work.id],
                )
                .unwrap(),
            1
        );
        assert_eq!(
            connection
                .execute(
                    "UPDATE timers
                     SET summary = 'offline-edited-timer',
                         payload_json = json_set(payload_json, '$.instruction', 'offline-edited-timer')
                     WHERE timer_id = ?1",
                    [&timer.id],
                )
                .unwrap(),
            1
        );
    }

    let host = RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("done"))).unwrap();
    let incarnation = host.active_agent_identity(&agent_id).unwrap().incarnation;
    let observation = StartupObservation::with_id("startup_4707_offline_edit".into());
    host.begin_quarantine_report(&observation).await;
    host.recover_startup_observed(&observation).await.unwrap();
    let runtime = host.default_runtime().await.unwrap();
    host.publish_quarantine_report().await;

    assert!(!host.agent_is_quarantined(&agent_id, incarnation).await);
    let report = serde_json::to_value(read_quarantine_report(host.config().as_ref())).unwrap();
    assert!(report["summary"]["current"]["entries"]
        .as_array()
        .unwrap()
        .is_empty());

    let built = runtime
        .preview_prompt(
            "inspect post-edit context".into(),
            AuthorityClass::OperatorInstruction,
        )
        .await
        .unwrap();
    assert!(!built.context_sections.is_empty());
    assert_eq!(
        runtime
            .latest_work_item(&work.id)
            .await
            .unwrap()
            .unwrap()
            .objective,
        "offline-edited-work-objective"
    );
    assert_eq!(
        runtime
            .latest_timer(&timer.id)
            .await
            .unwrap()
            .unwrap()
            .content
            .instruction
            .as_deref(),
        Some("offline-edited-timer")
    );

    let mut second_prompt = MessageEnvelope::new(
        agent_id,
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: Some("operator-4707".into()),
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "followup turn after offline sqlite edit".into(),
        },
    );
    second_prompt.id = "msg-4707-turn-2".into();
    runtime.enqueue(second_prompt).await.unwrap();
    wait_for_agent_inputs_settled(&runtime).await;
    assert_eq!(
        runtime
            .runtime_db()
            .queue_entries()
            .latest("msg-4707-turn-2")
            .unwrap()
            .unwrap()
            .status,
        QueueEntryStatus::Processed
    );

    let updated_work = runtime
        .update_work_item_fields(
            work.id.clone(),
            Some("post-restart-work-objective".into()),
            None,
            None,
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(updated_work.objective, "post-restart-work-objective");

    drop(runtime);
    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn concurrent_work_and_scheduling_canonical_drift_reloads_and_retries_without_aborting() {
    use crate::types::WorkItemPlanStatus;

    let (_home, host) = canonical_test_host();
    let runtime = host.default_runtime().await.unwrap();
    let work = runtime
        .create_work_item(
            "warm work objective".into(),
            Some(WorkItemPlanStatus::Ready),
            None,
            Vec::new(),
        )
        .await
        .unwrap();
    let timer = runtime
        .schedule_timer(3_600_000, None, Some("warm timer instruction".into()))
        .await
        .unwrap();

    // Mutate canonical SQLite rows behind the warm resident Work and Scheduling domains
    // without publishing a new Work observation or refreshing `scheduling_domain_records`.
    runtime
        .runtime_db()
        .transaction(|tx| {
            assert_eq!(
                tx.execute(
                    "UPDATE work_items
                     SET blocked_by = 'concurrent-canonical-blocker',
                         payload_json = json_set(payload_json, '$.blocked_by', 'concurrent-canonical-blocker')
                     WHERE work_item_id = ?1",
                    [&work.id],
                )?,
                1
            );
            assert_eq!(
                tx.execute(
                    "UPDATE timers
                     SET summary = 'concurrent-canonical-timer',
                         payload_json = json_set(payload_json, '$.instruction', 'concurrent-canonical-timer')
                     WHERE timer_id = ?1",
                    [&timer.id],
                )?,
                1
            );
            Ok(())
        })
        .unwrap();

    let updated_work = runtime
        .update_work_item_fields(
            work.id.clone(),
            Some("retried-work-objective".into()),
            None,
            None,
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(updated_work.objective, "retried-work-objective");
    assert_eq!(
        updated_work.blocked_by.as_deref(),
        Some("concurrent-canonical-blocker"),
        "Work reload-and-retry must preserve concurrent canonical fields"
    );

    let cancelled_timer = runtime.cancel_timer(&timer.id).await.unwrap();
    assert_eq!(cancelled_timer.status, TimerStatus::Cancelled);
    assert_eq!(
        cancelled_timer.content.instruction.as_deref(),
        Some("concurrent-canonical-timer"),
        "Scheduling reload-and-retry must preserve concurrent canonical fields"
    );

    drop(runtime);
    host.shutdown().await.unwrap();
}
