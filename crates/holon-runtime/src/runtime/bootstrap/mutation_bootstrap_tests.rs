use super::*;
use crate::{host::RuntimeHost, provider::StubProvider};

fn build_for_retry(
    host: &RuntimeHost,
    data_dir: PathBuf,
    workspace: PathBuf,
    agent_id: &str,
) -> Result<RuntimeHandle> {
    RuntimeHandle::new_internal(
        agent_id,
        data_dir,
        workspace,
        String::new(),
        Arc::new(StubProvider::new("unused")),
        agent_id.into(),
        ContextConfig::default(),
        ContextConfig::default(),
        None,
        RuntimeModelCatalog::default(),
        Vec::new(),
        crate::tool::helpers::DEFAULT_TOOL_OUTPUT_TOKENS,
        crate::tool::helpers::MAX_TOOL_OUTPUT_TOKENS,
        crate::web::WebConfig::default(),
        None,
        Some(host.runtime_db().clone()),
        Some(host.bridge()),
        None,
        Arc::new(SystemClock),
    )
}

fn register_retry_identity(host: &RuntimeHost, agent_id: &str) {
    use crate::types::{
        AgentCanonicalRecordSet, AgentIdentityRecord, AgentKind, AgentOwnership,
        AgentProfilePreset, AgentVisibility,
    };
    // Match Host's contract: reserve bootstrap only for a registered agent.
    host.runtime_db()
        .agent_identities()
        .create_with_relations(
            &AgentIdentityRecord::new(
                agent_id,
                AgentKind::Default,
                AgentVisibility::Public,
                AgentOwnership::SelfOwned,
                AgentProfilePreset::PublicNamed,
                None,
                None,
            ),
            &AgentCanonicalRecordSet::default(),
        )
        .unwrap();
}

fn retry_host(home: &std::path::Path, agent_id: &str) -> RuntimeHost {
    std::fs::write(
        home.join("config.json"),
        r#"{"model":{"default":"openai/gpt-5.4"}}"#,
    )
    .unwrap();
    let config = AppConfig::load_with_home(Some(home.to_path_buf())).unwrap();
    let host =
        RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("unused"))).unwrap();
    register_retry_identity(&host, agent_id);
    host
}

#[tokio::test]
async fn standalone_bootstrap_samples_injected_recovery_clock_once() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct SamplingClock {
        samples: AtomicUsize,
    }

    impl Clock for SamplingClock {
        fn now(&self) -> chrono::DateTime<chrono::Utc> {
            let sample = self.samples.fetch_add(1, Ordering::SeqCst);
            chrono::DateTime::from_timestamp(1_700_000_000 + sample as i64, 0).unwrap()
        }
    }

    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let clock = Arc::new(SamplingClock {
        samples: AtomicUsize::new(0),
    });
    for expected_samples in 1..=2 {
        let runtime = RuntimeHandle::new_with_clock(
            "sampled-recovery",
            home.path().to_path_buf(),
            workspace.path().to_path_buf(),
            String::new(),
            Arc::new(StubProvider::new("unused")),
            "sampled-recovery".into(),
            ContextConfig::default(),
            clock.clone(),
        )
        .unwrap();
        assert_eq!(clock.samples.load(Ordering::SeqCst), expected_samples);
        drop(runtime);
    }
}

#[tokio::test]
async fn storage_setup_failure_leaves_same_host_owner_retryable() {
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let host = retry_host(home.path(), "setup-retry");
    let data_dir = home.path().join("setup-retry");
    std::fs::write(&data_dir, "blocks the agent directory").unwrap();
    let owner = host.bridge().mutation_owner_for("setup-retry", 1).unwrap();
    let error = build_for_retry(
        &host,
        data_dir.clone(),
        workspace.path().to_path_buf(),
        "setup-retry",
    )
    .err()
    .expect("a file cannot be used as the agent directory");
    assert!(error.to_string().contains("failed to create"));
    assert!(owner.capture().unwrap().is_none());
    assert!(host
        .runtime_db()
        .agent_states()
        .latest("setup-retry")
        .unwrap()
        .is_none());
    std::fs::remove_file(&data_dir).unwrap();
    let runtime = build_for_retry(
        &host,
        data_dir,
        workspace.path().to_path_buf(),
        "setup-retry",
    )
    .unwrap();
    assert!(runtime.inner.mutation_owner.capture().unwrap().is_some());
}

#[tokio::test]
async fn cache_decode_failure_retains_exact_posture_ack_for_same_host_retry() {
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let host = retry_host(home.path(), "cache-retry");
    let data_dir = home.path().join("cache-retry");
    let build = || {
        build_for_retry(
            &host,
            data_dir.clone(),
            workspace.path().to_path_buf(),
            "cache-retry",
        )
    };
    let runtime = build().unwrap();
    let capability = runtime
        .default_external_trigger(crate::types::CallbackDeliveryMode::WakeHint)
        .await
        .unwrap();
    let descriptor = host
        .runtime_db()
        .external_triggers()
        .latest(&capability.external_trigger_id)
        .unwrap()
        .unwrap();
    let mut before = runtime.agent_state().await.unwrap();
    before.status = crate::types::AgentStatus::AwakeRunning;
    before.current_run_id = Some("unsettled-before-bootstrap".into());
    before.total_input_tokens = 413;
    runtime.storage().write_agent_for_fixture(&before).unwrap();
    drop(runtime);
    let connection = host.runtime_db().connection().unwrap();
    connection
            .execute(
                "UPDATE external_triggers SET payload_json = 'invalid-json' WHERE external_trigger_id = ?1",
                [&descriptor.external_trigger_id],
            )
            .unwrap();
    assert!(build().is_err(), "cache must decode the corrupted trigger");
    let committed = host
        .runtime_db()
        .agent_states()
        .latest("cache-retry")
        .unwrap()
        .unwrap();
    assert_ne!(
        committed, before,
        "canonical posture ACK precedes cache decode"
    );
    assert_eq!(committed.total_input_tokens, 413);
    let owner = host.bridge().mutation_owner_for("cache-retry", 1).unwrap();
    {
        let reservation = owner.reserve().await.unwrap();
        let recovery = reservation.recovery().unwrap().unwrap();
        assert_eq!(recovery.committed_state.as_deref(), Some(&committed));
        assert!(recovery.known.is_some());
    }
    connection
        .execute(
            "UPDATE external_triggers SET payload_json = ?1 WHERE external_trigger_id = ?2",
            rusqlite::params![
                serde_json::to_string(&descriptor).unwrap(),
                descriptor.external_trigger_id
            ],
        )
        .unwrap();
    let runtime = build().unwrap();
    assert_eq!(runtime.agent_state().await.unwrap(), committed);
    assert_eq!(
        host.runtime_db()
            .agent_states()
            .latest("cache-retry")
            .unwrap(),
        Some(committed)
    );
}

#[tokio::test]
async fn tiny_pending_hint_keeps_same_host_bootstrap_available() {
    use crate::runtime::{
        input_evidence_budget::InputEvidenceBudgetLedger,
        resident_input_evidence::InputEvidenceScope,
    };
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let host = retry_host(home.path(), "budget-retry");
    let data_dir = home.path().join("budget-retry");
    let runtime = build_for_retry(
        &host,
        data_dir.clone(),
        workspace.path().to_path_buf(),
        "budget-retry",
    )
    .unwrap();
    let mut before = runtime.agent_state().await.unwrap();
    let scope = InputEvidenceScope {
        agent_id: before.id.clone(),
        identity_incarnation: runtime.inner.identity_incarnation,
    };
    let message = crate::types::MessageEnvelope::new(
        &scope.agent_id,
        crate::types::MessageKind::OperatorPrompt,
        crate::types::MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        crate::types::AuthorityClass::OperatorInstruction,
        crate::types::Priority::Normal,
        crate::types::MessageBody::Text {
            text: "durably accepted before cold activation".into(),
        },
    );
    let message = host
        .runtime_db()
        .messages()
        .append_with_index_changes_in_scope(&scope, &message, &[])
        .unwrap()
        .record;
    host.runtime_db()
        .transaction(|tx| {
            crate::runtime_db::repositories::upsert_queue_entry_tx(
                tx,
                &crate::types::QueueEntryRecord {
                    message_id: message.id.clone(),
                    agent_id: scope.agent_id.clone(),
                    priority: message.priority.clone(),
                    status: crate::types::QueueEntryStatus::Queued,
                    created_at: message.created_at,
                    updated_at: message.created_at,
                },
            )
        })
        .unwrap();
    before.pending = 1;
    runtime.storage().write_agent_for_fixture(&before).unwrap();
    drop(runtime);
    let (owner, mut reservation) = host
        .bridge()
        .claim_reserved_mutation_owner(&scope.agent_id, scope.identity_incarnation)
        .unwrap();
    let tiny_budget = InputEvidenceBudgetLedger::new(crate::config::StateMemoryLimits {
        pending_per_agent_bytes: 1,
        ..Default::default()
    })
    .unwrap();
    let setup = prepare_runtime_storage_setup(
        &scope.agent_id,
        data_dir.clone(),
        workspace.path().to_path_buf(),
        Some(host.runtime_db().clone()),
    )
    .unwrap();
    let result = prepare_runtime_storage_owned(
        setup,
        Some(&mut reservation),
        &ContextConfig::default(),
        None,
        &tiny_budget,
        chrono::Utc::now(),
    );
    let prepared = result.unwrap();
    assert_eq!(prepared.state.pending, 1);
    assert_eq!(prepared.queue.selections().next().unwrap().id, message.id);
    assert!(prepared.queue.shared_messages().next().is_none());
    reservation
        .publish(Arc::new(prepared.state.clone()))
        .unwrap();
    assert!(reservation.recovery().unwrap().is_none());
    assert!(owner.capture().unwrap().is_some());
    drop(prepared);
    drop(reservation);
    let runtime = build_for_retry(
        &host,
        data_dir.clone(),
        workspace.path().to_path_buf(),
        &scope.agent_id,
    )
    .unwrap();
    assert_eq!(runtime.agent_state().await.unwrap().pending, 1);
    assert!(runtime.inner.mutation_owner.capture().unwrap().is_some());
    drop(runtime);
    host.runtime_db()
        .transaction(|tx| {
            tx.execute(
                "UPDATE messages SET payload_json=json_remove(payload_json,'$.body')
                     WHERE evidence_id=?1",
                [&message.id],
            )?;
            Ok(())
        })
        .unwrap();
    let runtime = build_for_retry(
        &host,
        data_dir,
        workspace.path().to_path_buf(),
        &scope.agent_id,
    )
    .unwrap();
    assert_eq!(runtime.agent_state().await.unwrap().pending, 1);
}

#[tokio::test]
async fn stale_settled_execution_binding_is_cleared_during_preparation() {
    use crate::domain::execution_protocol::{
        AdmittedFences, ExecutionAttempt, ExecutionBinding, ExecutionOrigin, ExecutionPriority,
        ExecutionProvenance, ExecutionSource, ExecutionSourceIdentity, ExecutionTrust,
    };
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let agent_id = "stale-binding";
    let host = retry_host(home.path(), agent_id);
    let data_dir = home.path().join(agent_id);
    let runtime = build_for_retry(
        &host,
        data_dir.clone(),
        workspace.path().to_path_buf(),
        agent_id,
    )
    .unwrap();
    let mut state = runtime.agent_state().await.unwrap();
    let source_message_id = format!("agent_bootstrap_message:{agent_id}:1");
    let attempt_id = format!("activation:message:{source_message_id}");
    state.current_execution_binding = Some(crate::types::WorkItemExecutionBinding {
        activation_id: Some(attempt_id.clone()),
        admission_provenance: None,
        source_message_id: source_message_id.clone(),
        turn_id: "turn_stale".into(),
        owner: None,
        work_item_id: None,
        claimed_work_revision: None,
    });
    runtime.storage().write_agent_for_fixture(&state).unwrap();
    drop(runtime);
    let attempt = ExecutionAttempt {
        input_projection: None,
        attempt_id: attempt_id.clone(),
        agent_id: agent_id.to_string(),
        source_message_id: Some(source_message_id.clone()),
        source: ExecutionSource {
            identity: ExecutionSourceIdentity::QueueMessage {
                message_id: source_message_id.clone(),
            },
            generation: 1,
        },
        binding: ExecutionBinding::AgentLifecycle {
            agent_id: agent_id.to_string(),
        },
        provenance: ExecutionProvenance {
            origin: ExecutionOrigin::System,
            trust: ExecutionTrust::RuntimeInstruction,
            priority: ExecutionPriority::Normal,
            correlation_id: None,
            causation_id: None,
        },
        admitted_fences: AdmittedFences {
            source_revision: 1,
            work_item_source_revision: None,
            work_item_generation: None,
            rejoin: None,
            agent_control_revision: 1,
            host_registry_revision: 1,
        },
        state: crate::domain::execution_protocol::ExecutionAttemptState::Settled,
        run_id: None,
        turn_id: Some("turn_stale".into()),
        recovery_of_attempt_id: None,
        terminal_outcome_id: Some(format!("outcome:message:{source_message_id}")),
        admitted_at: "2026-11-01T00:00:00Z".into(),
        terminal_at: Some("2026-11-01T00:00:01Z".into()),
    };
    host.runtime_db()
        .transaction(|tx| {
            tx.execute(
                "INSERT INTO execution_protocol_attempts
                     (agent_id,attempt_id,lifecycle_state,source_identity_json,source_generation,
                      recovery_of_attempt_id,terminal_outcome_id,payload_json)
                     VALUES(?1,?2,'settled',?3,1,NULL,?4,?5)",
                rusqlite::params![
                    agent_id,
                    attempt_id,
                    serde_json::to_string(&attempt.source.identity).unwrap(),
                    attempt.terminal_outcome_id,
                    serde_json::to_string(&attempt).unwrap(),
                ],
            )?;
            Ok(())
        })
        .unwrap();
    let connection = host.runtime_db().connection().unwrap();
    let runtime =
        build_for_retry(&host, data_dir, workspace.path().to_path_buf(), agent_id).unwrap();
    let recovered = runtime.agent_state().await.unwrap();
    assert!(
        recovered.current_execution_binding.is_none(),
        "a settled attempt binding must not survive preparation"
    );
    let cleared: usize = connection
        .query_row(
            "SELECT COUNT(*) FROM audit_events WHERE kind='stale_execution_binding_cleared'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(cleared, 1);
}

#[tokio::test]
async fn invalid_pure_configuration_does_not_fence_the_owner_and_can_be_retried() {
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    std::fs::write(
        home.path().join("config.json"),
        r#"{"model":{"default":"openai/gpt-5.4"}}"#,
    )
    .unwrap();
    let mut invalid = AppConfig::load_with_home(Some(home.path().to_path_buf())).unwrap();
    let host =
        RuntimeHost::new_with_provider(invalid.clone(), Arc::new(StubProvider::new("unused")))
            .unwrap();
    register_retry_identity(&host, "config-retry");
    let bridge = host.bridge();
    let owner = bridge.mutation_owner_for("config-retry", 1).unwrap();
    invalid.stored_config.decision.enabled = Some(true);
    invalid.stored_config.decision.model = None;
    let build = |reconfig| {
        RuntimeHandle::new_internal(
            "config-retry",
            home.path().join("agents/config-retry"),
            workspace.path().to_path_buf(),
            String::new(),
            Arc::new(StubProvider::new("unused")),
            "config-retry".into(),
            ContextConfig::default(),
            ContextConfig::default(),
            None,
            RuntimeModelCatalog::default(),
            Vec::new(),
            crate::tool::helpers::DEFAULT_TOOL_OUTPUT_TOKENS,
            crate::tool::helpers::MAX_TOOL_OUTPUT_TOKENS,
            crate::web::WebConfig::default(),
            reconfig,
            Some(host.runtime_db().clone()),
            Some(bridge.clone()),
            None,
            Arc::new(SystemClock),
        )
    };
    let error = build(Some(ProviderReconfigurator { config: invalid }))
        .err()
        .expect("invalid decision config must fail");
    assert!(error
        .to_string()
        .contains("decision.enabled requires decision.model"));
    // The preexisting owner epoch remains valid; neither claim nor begin ran.
    assert!(owner.capture().unwrap().is_none());
    let runtime = build(None).unwrap();
    assert!(runtime.inner.mutation_owner.capture().unwrap().is_some());
}
