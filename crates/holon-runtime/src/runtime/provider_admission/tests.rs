mod auxiliary_dispatch;
mod candidate_reselection;
mod cooldown_wait;
mod empty_truncation_settlement;
mod exhausted_epoch;
mod failure_messages;
mod local_dispatch;
mod payment_required;
mod probe_frontier;
mod rate_limited;
mod repair_blocks;
mod root_fairness;
mod stale_admission;

use super::*;
use crate::{
    config::{AppConfig, ProviderId, RuntimeModelCatalog},
    context::ContextConfig,
    provider::{build_provider_from_config, ModelBlock, ProviderTurnRequest},
    runtime::{
        bootstrap::ProviderReconfigurator,
        scheduler_executor::{RunLoopPoll, SchedulerDecisionExecutor},
    },
    types::{MessageBody, MessageDeliverySurface, MessageKind, Priority},
};
use holon_domain::execution_protocol::TurnAttribution;

fn runtime() -> (tempfile::TempDir, RuntimeHandle) {
    runtime_with_urls(["http://127.0.0.1:1/v1", "http://127.0.0.1:2"])
}

#[test]
fn exact_continuations_cooling_pause_retains_source_and_blocker_across_restart() {
    for kind in [
        ContinuationDispatch::TaskResult,
        ContinuationDispatch::Timer,
        ContinuationDispatch::TimerWait,
    ] {
        run_continuation_dispatch(kind, ContinuationDispatchFault::LocalCooling);
    }
}

#[test]
fn exact_interrupted_recovery_replay_preserves_wait_and_task_owner() {
    for (case, kind) in [
        ("task_result", ContinuationDispatch::TaskResult),
        ("timer_wait", ContinuationDispatch::TimerWait),
    ] {
        run_continuation_dispatch_labeled(
            case,
            kind,
            ContinuationDispatchFault::HttpFailureInterruptedReplay,
        );
    }
}

#[test]
fn exact_timer_wait_provider_recovery_rejects_changed_authority() {
    for change in [
        RecoveryAuthorityChange::Paused,
        RecoveryAuthorityChange::Runnable,
        RecoveryAuthorityChange::Terminal,
        RecoveryAuthorityChange::ReplacedWait,
    ] {
        run_continuation_dispatch(
            ContinuationDispatch::TimerWait,
            ContinuationDispatchFault::HttpFailureWithAuthority(change),
        );
    }
}

fn runtime_with_urls(urls: [&str; 2]) -> (tempfile::TempDir, RuntimeHandle) {
    let home = tempfile::tempdir().unwrap();
    let config = config_with_urls(home.path(), urls);
    let runtime = open_runtime(home.path(), config);
    (home, runtime)
}

fn continuation_runtime_with_urls(urls: [&str; 2]) -> (tempfile::TempDir, RuntimeHandle) {
    let home = tempfile::tempdir().unwrap();
    let config = config_with_urls(home.path(), urls);
    let context = crate::runtime::tests::support::continuation_ready_context_config(&home, 40_000);
    let runtime = open_runtime_with_context(
        home.path(),
        config,
        Arc::new(crate::runtime::clock::SystemClock),
        context,
    );
    (home, runtime)
}

fn config_with_urls(home: &std::path::Path, urls: [&str; 2]) -> AppConfig {
    // Resolve only after the fixture supplies its model and fake credentials.
    let mut config =
        AppConfig::load_with_home_for_config_inspection(Some(home.to_path_buf())).unwrap();
    config.default_model = ModelRouteRef::parse("openai@default/gpt-5.4").unwrap();
    config.fallback_models =
        vec![ModelRouteRef::parse("anthropic@default/claude-sonnet-4-6").unwrap()];
    for (id, url) in [
        (ProviderId::openai(), urls[0]),
        (ProviderId::anthropic(), urls[1]),
    ] {
        let provider = config.providers.get_mut(&id).unwrap();
        provider.base_url = url.into();
        provider.credential = Some("admission-test-key".into());
    }
    config
}

fn open_runtime(home: &std::path::Path, config: AppConfig) -> RuntimeHandle {
    open_runtime_with_clock(home, config, Arc::new(crate::runtime::clock::SystemClock))
}

fn open_runtime_with_clock(
    home: &std::path::Path,
    config: AppConfig,
    clock: Arc<dyn crate::runtime::clock::Clock>,
) -> RuntimeHandle {
    open_runtime_with_context(
        home,
        config,
        clock,
        crate::runtime::tests::support::context_config(),
    )
}

fn open_runtime_with_context(
    home: &std::path::Path,
    config: AppConfig,
    clock: Arc<dyn crate::runtime::clock::Clock>,
    context: ContextConfig,
) -> RuntimeHandle {
    let provider = build_provider_from_config(&config).unwrap();
    let runtime = RuntimeHandle::new_with_clock(
        "default",
        home.join("data"),
        home.to_path_buf(),
        "http://127.0.0.1:7878".into(),
        provider,
        "default".into(),
        context,
        clock,
    )
    .unwrap();
    let mut snapshot = (*runtime.inner.config_snapshot.load_full()).clone();
    snapshot.user_home_dir = None;
    snapshot.model_catalog = RuntimeModelCatalog::from_config(&config);
    snapshot.provider_reconfig = Some(ProviderReconfigurator { config });
    runtime.inner.config_snapshot.store(Arc::new(snapshot));
    // Unlike configured bootstrap, new_with_clock starts without a model catalog.
    runtime.restore_provider_parking_deadlines().unwrap();
    runtime
}

fn operator() -> MessageEnvelope {
    MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "continue".into(),
        },
    )
    .with_admission(
        MessageDeliverySurface::CliPrompt,
        AdmissionContext::LocalProcess,
    )
}

async fn persist_protocol_for_fixture(
    runtime: &RuntimeHandle,
    protocol: &crate::domain::execution_protocol::ExecutionProtocolState,
) -> Result<()> {
    let db = runtime.inner.runtime_db.clone();
    let protocol = protocol.clone();
    runtime
        .commit_input_evidence(crate::ids::audit_event_id(), move |scope| {
            db.transaction(|tx| {
                crate::runtime_db::transitions::execution_protocol_repository::persist_state_tx(
                    tx, &protocol,
                )?;
                let facts = protocol
            .work_items
            .iter()
            .map(|(id, record)| {
                crate::runtime_db::input_evidence_snapshot::CanonicalInputEvidence::WorkExecution {
                    work_item_id: id.clone(),
                    record: record.clone(),
                }
            })
            .collect::<Vec<_>>();
                crate::runtime_db::input_evidence_writes::acknowledge_input_evidence_tx(
                    tx,
                    scope,
                    (),
                    &facts,
                )
            })
        })
        .await
}

fn cool_quota(runtime: &RuntimeHandle, candidate: &Candidate) {
    use crate::runtime_db::provider_admission::ProviderAdmissionReservation;
    let now = runtime.now();
    let ProviderAdmissionReservation::Granted(lease) = runtime
        .inner
        .runtime_db
        .reserve_provider_admission(&candidate.scopes, now, PROBE_LEASE)
        .unwrap()
    else {
        panic!("initially healthy candidate");
    };
    runtime
        .inner
        .runtime_db
        .record_provider_admission_failure(
            &lease,
            candidate.quota.as_ref().unwrap(),
            ProviderCooldownPolicy::HardQuota,
            now,
            Some(now + Duration::days(1)),
            &candidate.model.as_string(),
        )
        .unwrap();
}

#[test]
fn api_credential_quota_identity_is_coarse_and_does_not_cross_endpoint_or_credential() {
    use crate::provider::{ProviderQuotaIdentity, ProviderQuotaIdentityConfidence};

    let (_home, runtime) = runtime();
    let snapshot = runtime.inner.config_snapshot.load();
    let config = &snapshot.provider_reconfig.as_ref().unwrap().config;
    let mut endpoint = config.providers.get(&ProviderId::openai()).unwrap().clone();
    let identity = ProviderQuotaIdentity::for_api_credential(&endpoint).unwrap();
    assert_eq!(identity.confidence, ProviderQuotaIdentityConfidence::Coarse);
    assert!(!identity.scope.contains("admission-test-key"));
    endpoint.base_url.push('/');
    assert_eq!(
        ProviderQuotaIdentity::for_api_credential(&endpoint).unwrap(),
        identity
    );
    endpoint.credential = Some("another-credential".into());
    assert_ne!(
        ProviderQuotaIdentity::for_api_credential(&endpoint).unwrap(),
        identity
    );
    endpoint.credential = Some("admission-test-key".into());
    endpoint.base_url = "http://127.0.0.1:3".into();
    assert_ne!(
        ProviderQuotaIdentity::for_api_credential(&endpoint).unwrap(),
        identity
    );
    endpoint.auth.kind = crate::config::CredentialKind::OAuth;
    assert!(ProviderQuotaIdentity::for_api_credential(&endpoint).is_none());
}

#[tokio::test]
async fn whole_chain_cooling_keeps_input_unclaimed_and_creates_no_turn_or_charge() {
    let (_home, runtime) = runtime();
    let state = runtime.agent_state().await.unwrap();
    let chain = runtime.provider_admission_chain(&state).unwrap().unwrap();
    assert_eq!(chain.candidates.len(), 2);
    for candidate in &chain.candidates {
        cool_quota(&runtime, candidate);
    }
    let message = runtime.enqueue(operator()).await.unwrap();
    for _ in 0..4 {
        assert!(matches!(
            SchedulerDecisionExecutor::new(&runtime)
                .poll()
                .await
                .unwrap(),
            RunLoopPoll::Idle
        ));
    }
    let parked = runtime
        .inner
        .runtime_db
        .provider_queue_parking("default", &message.id)
        .unwrap()
        .unwrap();
    assert_eq!(parked.reason, "chain_cooling");
    let episode = runtime
        .inner
        .runtime_db
        .provider_recovery_episode(&parked.episode_key)
        .unwrap()
        .unwrap();
    assert_eq!(episode.total_requests, 0);
    assert_eq!(runtime.inner.agent.lock().await.queue.len(), 1);
    assert!(runtime
        .agent_state()
        .await
        .unwrap()
        .current_turn_id
        .is_none());
    assert!(runtime
        .inner
        .runtime_db
        .transitions()
        .load_execution_protocol_state_if_initialized("default")
        .unwrap()
        .is_none_or(|state| state.attempts.is_empty()));
    assert!(SchedulerDecisionExecutor::new(&runtime)
        .transition_run_loop_idle_to_sleep(Some(parked.not_before))
        .await
        .unwrap()
        .is_some());
}

#[tokio::test]
async fn legacy_quota_rekey_rechecks_existing_parking_and_uses_healthy_fallback() {
    use crate::provider::ProviderQuotaIdentity;
    use crate::runtime_db::provider_admission::ProviderQueueParking;

    let (_home, runtime) = runtime();
    let state = runtime.agent_state().await.unwrap();
    let initial_chain = runtime.provider_admission_chain(&state).unwrap().unwrap();
    let primary = &initial_chain.candidates[0];
    let config_snapshot = runtime.inner.config_snapshot.load();
    let config = &config_snapshot.provider_reconfig.as_ref().unwrap().config;
    let endpoint = config.providers.get(&primary.model.provider).unwrap();
    let identity = ProviderQuotaIdentity::for_api_credential(endpoint).unwrap();
    let legacy_key = serde_json::to_string(&identity).unwrap();
    let now = runtime.now();
    let deadline = now + Duration::hours(8);
    runtime
        .runtime_db()
        .record_provider_quota_failure(
            &legacy_key,
            "legacy-coarse-incident",
            &crate::runtime_db::migrations::timestamp(now),
            Some(&crate::runtime_db::migrations::timestamp(deadline)),
            "rate_limited",
            &primary.model.as_string(),
        )
        .unwrap();

    let message = runtime.enqueue(operator()).await.unwrap();
    runtime
        .runtime_db()
        .park_provider_queue(&ProviderQueueParking {
            agent_id: "default".into(),
            message_id: message.id.clone(),
            chain_fingerprint: initial_chain.fingerprint.clone(),
            episode_key: "legacy-episode".into(),
            not_before: deadline,
            reason: "chain_cooling".into(),
        })
        .unwrap();

    let chain = runtime.provider_admission_chain(&state).unwrap().unwrap();
    let target_key =
        crate::runtime_db::provider_admission::quota_scope(&identity, &primary.model.as_string())
            .key()
            .to_owned();
    assert!(
        runtime
            .runtime_db()
            .provider_quota_incident(&legacy_key)
            .unwrap()
            .is_none(),
        "the chain must retire the legacy incident"
    );
    assert_eq!(
        runtime
            .runtime_db()
            .provider_quota_incident(&target_key)
            .unwrap()
            .unwrap()
            .next_retry_at
            .as_deref(),
        Some(crate::runtime_db::migrations::timestamp(deadline).as_str())
    );
    assert!(
        runtime
            .runtime_db()
            .provider_admission_blocked(&chain.candidates[0].scopes, now)
            .unwrap()
            .is_some(),
        "the migrated incident must still block its original model"
    );
    assert!(
        runtime
            .runtime_db()
            .provider_admission_blocked(&chain.candidates[1].scopes, now)
            .unwrap()
            .is_none(),
        "the migrated incident must not block the fallback model"
    );
    assert!(
        runtime
            .runtime_db()
            .provider_queue_parking("default", &message.id)
            .unwrap()
            .unwrap()
            .not_before
            <= runtime.now(),
        "successful rekey must make existing parking immediately recheckable"
    );

    let RunLoopPoll::Message(scheduled) = SchedulerDecisionExecutor::new(&runtime)
        .poll()
        .await
        .unwrap()
    else {
        panic!("stale parking must be replanned, not left parked");
    };
    let admission = scheduled.dispatch_plan.provider_admission.unwrap();
    assert_eq!(admission.model(), &chain.candidates[1].model);
    assert!(
        runtime
            .runtime_db()
            .provider_queue_parking("default", &message.id)
            .unwrap()
            .is_none(),
        "a successful fallback recheck must clear queue parking"
    );
}

#[tokio::test]
async fn cooling_primary_does_not_park_a_healthy_fallback() {
    let (_home, runtime) = runtime();
    let state = runtime.agent_state().await.unwrap();
    let chain = runtime.provider_admission_chain(&state).unwrap().unwrap();
    cool_quota(&runtime, &chain.candidates[0]);
    let message = runtime.enqueue(operator()).await.unwrap();
    let RunLoopPoll::Message(scheduled) = SchedulerDecisionExecutor::new(&runtime)
        .poll()
        .await
        .unwrap()
    else {
        panic!("healthy fallback must be admitted")
    };
    let admission = scheduled.dispatch_plan.provider_admission.unwrap();
    assert_eq!(admission.model(), &chain.candidates[1].model);
    assert_eq!(
        admission.episode().unwrap().total_requests,
        0,
        "reservation is not IO"
    );
    assert!(runtime
        .inner
        .runtime_db
        .provider_queue_parking("default", &message.id)
        .unwrap()
        .is_none());
    assert!(runtime
        .agent_state()
        .await
        .unwrap()
        .current_turn_id
        .is_none());
}

#[tokio::test]
async fn exact_external_wait_dispatch_uses_committed_canonical_fences() {
    external_wait_dispatch_with_claim_race(None).await;
}

#[tokio::test]
async fn exact_external_wait_dispatch_replans_changed_wait_snapshot() {
    external_wait_dispatch_with_claim_race(Some("wait")).await;
}

#[tokio::test]
async fn exact_external_wait_dispatch_replans_changed_work_item_snapshot() {
    external_wait_dispatch_with_claim_race(Some("work_item")).await;
}

#[tokio::test]
async fn exact_external_wait_dispatch_retries_agent_state_without_replacing_admission() {
    external_wait_dispatch_with_claim_race(Some("agent_state")).await;
}

async fn external_wait_dispatch_with_claim_race(race: Option<&'static str>) {
    use crate::{
        runtime::waiting::WaitForWakeKind,
        types::{CallbackDeliveryMode, CallbackDeliveryPayload, ExternalTriggerScope},
    };

    let (_home, runtime) = runtime();
    let chain = runtime
        .provider_admission_chain(&runtime.agent_state().await.unwrap())
        .unwrap()
        .unwrap();
    // An expired transport incident makes the primary reservation exclusive,
    // without changing legacy quota selection or advancing scheduler time.
    let past = runtime.now() - Duration::days(1);
    let crate::runtime_db::provider_admission::ProviderAdmissionReservation::Granted(lease) =
        runtime
            .inner
            .runtime_db
            .reserve_provider_admission(&chain.candidates[0].scopes, past, PROBE_LEASE)
            .unwrap()
    else {
        panic!("healthy transport");
    };
    runtime
        .inner
        .runtime_db
        .record_provider_admission_failure(
            &lease,
            &chain.candidates[0].connection,
            ProviderCooldownPolicy::Transport,
            past,
            None,
            &chain.candidates[0].model.as_string(),
        )
        .unwrap();
    let work = runtime
        .create_work_item("resume after callback".into(), None, None, Vec::new())
        .await
        .unwrap();
    runtime.pick_work_item(work.id.clone()).await.unwrap();
    let trigger = runtime
        .create_external_trigger(
            "admission regression".into(),
            "test".into(),
            ExternalTriggerScope::Agent,
            CallbackDeliveryMode::WakeHint,
            None,
            None,
        )
        .await
        .unwrap();
    let wait = runtime
        .register_wait_for(
            "default",
            Some(work.id.clone()),
            WaitForWakeKind::External,
            None,
            "wait for callback".into(),
            None,
        )
        .await
        .unwrap();
    // Model the committed yield; registration alone has no terminal attempt.
    let mut protocol = runtime
        .inner
        .runtime_db
        .transitions()
        .load_execution_protocol_state_if_initialized("default")
        .unwrap()
        .unwrap();
    protocol.work_items.insert(
        work.id.clone(),
        crate::domain::execution_protocol::WorkItemExecutionRecord {
            source_revision: wait.work_item.as_ref().unwrap().revision,
            state: crate::domain::execution_protocol::WorkItemExecutionState::Waiting {
                generation: 1,
                wait: crate::domain::execution_protocol::WaitReference {
                    wait_id: wait.condition.id.clone(),
                },
            },
        },
    );
    persist_protocol_for_fixture(&runtime, &protocol)
        .await
        .unwrap();
    runtime
        .deliver_callback(
            &trigger.external_trigger_id,
            CallbackDeliveryPayload {
                body: None,
                content_type: None,
                correlation_id: None,
                causation_id: None,
            },
        )
        .await
        .unwrap();
    let observed = Arc::new(Mutex::new(None));
    if let Some(race) = race {
        let observed = observed.clone();
        let work_id = work.id.clone();
        let wait_id = wait.condition.id.clone();
        *runtime.inner.claim_snapshot_before_commit.lock().unwrap() = Some(Box::new(
            move |runtime, admission| {
                Box::pin(async move {
                    let admission = admission.expect("gate must precede the claim snapshot race");
                    assert_eq!(admission.episode()?.total_requests, 0);
                    {
                        let state = admission.state.lock().unwrap();
                        assert!(
                            state.lease.is_none(),
                            "candidate selection must not pre-reserve the send"
                        );
                        assert!(state.dispatch.is_none());
                    }
                    *observed.lock().unwrap() = Some((
                        Arc::downgrade(&admission),
                        admission.attempt.attempt_id.clone(),
                        admission.episode_key.clone(),
                    ));
                    match race {
                        "agent_state" => {
                            let mut mutation = runtime.begin_mutation().await?;
                            mutation.state.last_wake_reason =
                                Some("concurrent snapshot update".into());
                            mutation.persist_state(&runtime.inner.storage).await?;
                        }
                        "wait" => {
                            use crate::{
                                runtime::resident_work::{WorkFamily, WorkKey},
                                runtime_db::{
                                    transitions::{PostCommitEffects, TransitionCommit},
                                    work_snapshot::{
                                        prepare_work_write_tx, register_work_writes_tx,
                                    },
                                },
                            };

                            let expected_payload: String =
                                runtime.inner.runtime_db.connection()?.query_row(
                                    "SELECT payload_json FROM wait_conditions \
                                     WHERE wait_condition_id=?1 AND agent_id='default' \
                                     AND status='triggered'",
                                    [&wait_id],
                                    |row| row.get(0),
                                )?;
                            // The SQL reader rounds timestamps to milliseconds; preserve the
                            // original payload bytes and all non-fence facts for this CAS.
                            let mut condition: crate::types::WaitConditionRecord =
                                serde_json::from_str(&expected_payload)?;
                            assert_eq!(
                                condition.status,
                                crate::types::WaitConditionStatus::Triggered
                            );
                            let expected_updated_at = condition.updated_at;
                            condition.updated_at += Duration::seconds(1);
                            let keys = std::collections::BTreeSet::from([WorkKey::new(
                                WorkFamily::Wait,
                                &condition.id,
                            )]);
                            let mut mutation = runtime.begin_mutation().await?;
                            let request = mutation.owner_work_load_request()?;
                            mutation
                                .prepare_owner_work_request(&request.capture)
                                .await?;
                            let final_state = mutation.state.clone();
                            // Fixture-only original writer: move the OCC fence, not the wake
                            // or the production Triggered -> Triggered transition contract.
                            mutation
                                .commit_transition(crate::ids::audit_event_id(), |scope| {
                                    runtime.inner.runtime_db.transaction(|tx| {
                                        let proof = prepare_work_write_tx(tx, scope, &keys)?;
                                        anyhow::ensure!(
                                            tx.execute(
                                                "UPDATE wait_conditions SET updated_at=?1, payload_json=?2 \
                                                 WHERE wait_condition_id=?3 AND agent_id=?4 \
                                                 AND status='triggered' AND updated_at=?5 AND payload_json=?6",
                                                rusqlite::params![
                                                    crate::runtime_db::migrations::timestamp(condition.updated_at),
                                                    serde_json::to_string(&condition)?,
                                                    condition.id,
                                                    condition.agent_id,
                                                    crate::runtime_db::migrations::timestamp(expected_updated_at),
                                                    expected_payload,
                                                ],
                                            )? == 1,
                                            "fixture's original triggered wait snapshot changed"
                                        );
                                        let facts = register_work_writes_tx(
                                            tx,
                                            &proof,
                                            &keys,
                                            &Default::default(),
                                            &final_state,
                                            &request,
                                        )?;
                                        Ok(TransitionCommit {
                                            applied: true,
                                            effects: Box::new(PostCommitEffects {
                                                work_delta: Some(facts.delta),
                                                work_delta_requires_prepared_domain: true,
                                                ..Default::default()
                                            }),
                                            ..Default::default()
                                        })
                                    })
                                })
                                .await?;
                        }
                        "work_item" => {
                            let work = runtime
                                .inner
                                .runtime_db
                                .work_items()
                                .latest(&work_id)?
                                .expect("wait owner");
                            runtime
                                .update_work_item_fields(
                                    work_id,
                                    Some(format!("{} with concurrent update", work.objective)),
                                    None,
                                    None,
                                    None,
                                    None,
                                )
                                .await?;
                        }
                        _ => unreachable!(),
                    }
                    Ok(())
                })
            },
        ));
    }
    let RunLoopPoll::Message(scheduled) = SchedulerDecisionExecutor::new(&runtime)
        .poll()
        .await
        .unwrap()
    else {
        panic!("exact external wait must resume");
    };
    assert_eq!(
        scheduled.message.source_refs.get("wait_id"),
        Some(&wait.condition.id)
    );
    let admission = scheduled.dispatch_plan.provider_admission.unwrap();
    assert_eq!(
        admission.model(),
        &chain.candidates[0].model,
        "replanning must retain the original eligible route"
    );
    assert_eq!(admission.episode().unwrap().total_requests, 0);
    if let Some((old, attempt_id, episode_key)) = observed.lock().unwrap().as_ref() {
        assert_eq!(
            attempt_id, &admission.attempt.attempt_id,
            "the same source retains its deterministic canonical identity"
        );
        if race == Some("agent_state") {
            assert!(
                old.upgrade().is_some(),
                "AgentState retry must keep its valid guard"
            );
        } else {
            assert!(
                old.upgrade().is_none(),
                "a replanned dispatch must not reuse the superseded admission"
            );
        }
        assert_eq!(
            runtime
                .inner
                .runtime_db
                .provider_recovery_episode(episode_key)
                .unwrap()
                .unwrap()
                .total_requests,
            0,
            "no dispatch before atomic claim"
        );
    }
    let protocol = runtime
        .inner
        .runtime_db
        .transitions()
        .load_execution_protocol_state_if_initialized("default")
        .unwrap()
        .unwrap();
    let committed = &protocol.attempts[&admission.attempt.attempt_id];
    assert_eq!(
        admission.attempt.admitted_fences, committed.admitted_fences,
        "the preclaim guard must use the same aligned wait admission as the commit"
    );
    admission.before_dispatch().unwrap();
    assert_eq!(admission.episode().unwrap().total_requests, 1);
}

#[derive(Clone, Copy, Debug)]
enum ContinuationDispatch {
    TaskResult,
    Timer,
    TimerWait,
}

#[derive(Clone, Copy, Debug)]
enum ContinuationDispatchFault {
    None,
    HttpFailure,
    HttpFailureSecondHop,
    HttpFailureInterruptedReplay,
    HttpFailureWithAuthority(RecoveryAuthorityChange),
    LocalRejection,
    LocalCooling,
    LocalCoolingFallback,
}

#[derive(Clone, Copy, Debug)]
enum RecoveryAuthorityChange {
    Paused,
    Runnable,
    Terminal,
    ReplacedWait,
}

#[test]
fn exact_continuation_dispatches_with_canonical_fences() {
    for (case, kind) in [
        ("task_result", ContinuationDispatch::TaskResult),
        ("timer", ContinuationDispatch::Timer),
        ("timer_wait", ContinuationDispatch::TimerWait),
    ] {
        run_continuation_dispatch_labeled(case, kind, ContinuationDispatchFault::None);
    }
}

#[test]
fn exact_provider_recovery_preserves_business_blocker_and_task_owner() {
    for (case, kind) in [
        ("task_result", ContinuationDispatch::TaskResult),
        ("timer_wait", ContinuationDispatch::TimerWait),
    ] {
        run_continuation_dispatch_labeled(case, kind, ContinuationDispatchFault::HttpFailure);
    }
}

#[test]
fn exact_second_provider_hop_preserves_wait_generation() {
    for (case, kind) in [
        ("task_result", ContinuationDispatch::TaskResult),
        ("timer_wait", ContinuationDispatch::TimerWait),
    ] {
        run_continuation_dispatch_labeled(
            case,
            kind,
            ContinuationDispatchFault::HttpFailureSecondHop,
        );
    }
}

#[test]
fn exact_task_result_local_dispatch_rejection_preserves_settlement_obligation() {
    run_continuation_dispatch(
        ContinuationDispatch::TaskResult,
        ContinuationDispatchFault::LocalRejection,
    );
}

fn run_continuation_dispatch(kind: ContinuationDispatch, fault: ContinuationDispatchFault) {
    run_continuation_dispatch_with_fence(kind, fault, None);
}

/// Delegate one matrix row to the runner, but re-panic with the row's
/// `case=` label so a failing row is identifiable in the test output.
fn run_continuation_dispatch_labeled(
    case: &'static str,
    kind: ContinuationDispatch,
    fault: ContinuationDispatchFault,
) {
    let attempt = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        run_continuation_dispatch(kind, fault)
    }));
    if let Err(panic) = attempt {
        let detail = panic
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| panic.downcast_ref::<&'static str>().copied())
            .unwrap_or("panic without a message");
        std::panic::resume_unwind(Box::new(format!("case={case}: {detail}")));
    }
}

fn run_continuation_dispatch_with_fence(
    kind: ContinuationDispatch,
    fault: ContinuationDispatchFault,
    fence: Option<stale_admission::ParkedWaitFence>,
) {
    let thread = std::thread::Builder::new()
        .name("continuation-dispatch".into())
        .stack_size(8 * 1024 * 1024)
        .spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(continuation_dispatch_scenario(kind, fault, fence));
        })
        .unwrap();
    if let Err(panic) = thread.join() {
        std::panic::resume_unwind(panic);
    }
}

async fn continuation_dispatch_scenario(
    kind: ContinuationDispatch,
    fault: ContinuationDispatchFault,
    fence: Option<stale_admission::ParkedWaitFence>,
) {
    use crate::{
        domain::execution_protocol::{
            ExecutionBinding, WaitReference, WorkItemExecutionRecord, WorkItemExecutionState,
        },
        runtime::waiting::WaitForWakeKind,
        runtime_db::task_result_settlement::TaskResultSettlementState,
        types::{TaskKind, TaskRecord, TaskStatus},
    };
    use std::sync::atomic::Ordering;

    let server = OutageServer::start(false).await;
    server.healthy.store(
        matches!(
            fault,
            ContinuationDispatchFault::None
                | ContinuationDispatchFault::LocalRejection
                | ContinuationDispatchFault::LocalCooling
                | ContinuationDispatchFault::LocalCoolingFallback
        ),
        Ordering::SeqCst,
    );
    let fallback_server = if matches!(fault, ContinuationDispatchFault::LocalCoolingFallback) {
        let fallback = OutageServer::start(false).await;
        fallback.healthy.store(true, Ordering::SeqCst);
        Some(fallback)
    } else {
        None
    };
    let home = tempfile::tempdir().unwrap();
    let fallback_url = fallback_server
        .as_ref()
        .map_or(server.url.as_str(), |fallback| fallback.url.as_str());
    let mut config = config_with_urls(home.path(), [&server.url, fallback_url]);
    if matches!(fault, ContinuationDispatchFault::LocalCooling) {
        config.fallback_models.clear();
    }
    if matches!(fault, ContinuationDispatchFault::HttpFailureSecondHop) {
        config
            .fallback_models
            .push(ModelRouteRef::parse("openai@default/gpt-5.4-mini").unwrap());
    }
    let clock = Arc::new(crate::runtime::clock::TestClock::new(Utc::now()));
    let runtime = open_runtime_with_clock(home.path(), config.clone(), clock.clone());
    let captured = runtime
        .create_work_item("captured task owner".into(), None, None, Vec::new())
        .await
        .unwrap();
    let waiter = runtime
        .create_work_item("exact continuation waiter".into(), None, None, Vec::new())
        .await
        .unwrap();
    runtime.pick_work_item(waiter.id.clone()).await.unwrap();
    let task_id = "task-exact-dispatch";
    let mut task = TaskRecord {
        id: task_id.into(),
        agent_id: "default".into(),
        kind: TaskKind::CommandTask,
        status: TaskStatus::Running,
        created_at: runtime.now(),
        updated_at: runtime.now(),
        parent_message_id: None,
        work_item_id: Some(captured.id.clone()),
        summary: Some("cross-owner task".into()),
        detail: None,
        recovery: None,
    };
    let mut timer = None;
    let mut result_message_id = None;
    let registration = match kind {
        ContinuationDispatch::TaskResult => {
            runtime
                .persist_task_transition(&task, "task_created")
                .await
                .unwrap();
            None
        }
        ContinuationDispatch::Timer | ContinuationDispatch::TimerWait => {
            let scheduled = runtime
                .schedule_timer(60_000, None, Some("dispatch timer".into()))
                .await
                .unwrap();
            let registration = if matches!(kind, ContinuationDispatch::TimerWait) {
                Some(
                    runtime
                        .register_wait_for(
                            "default",
                            Some(waiter.id.clone()),
                            WaitForWakeKind::Timer,
                            Some(scheduled.id.clone()),
                            "wait for exact timer".into(),
                            None,
                        )
                        .await
                        .unwrap(),
                )
            } else {
                None
            };
            timer = Some(scheduled);
            registration
        }
    };
    runtime
        .update_work_item_fields(
            waiter.id.clone(),
            None,
            None,
            None,
            None,
            Some(Some("independent business blocker".into())),
        )
        .await
        .unwrap();
    let mut wait_id = registration.map(|registration| registration.condition.id);
    if let Some(mut timer) = timer {
        clock.advance(std::time::Duration::from_secs(60));
        runtime.fire_timer_record(&mut timer).await.unwrap();
    } else {
        let mut parent_turn = crate::types::TurnRecord::new("default", "turn-captured-task", 1);
        parent_turn.owner = Some(crate::types::TurnOwner::WorkItem {
            work_item_id: captured.id.clone(),
        });
        parent_turn.current_work_item_id = Some(captured.id.clone());
        let mut mutation = runtime.begin_mutation().await.unwrap();
        let prepared = crate::runtime_db::prepared_input_evidence::PreparedInputEvidence::turn(
            mutation.input_evidence_scope(),
            crate::ids::audit_event_id(),
            runtime.now(),
            parent_turn,
        )
        .unwrap();
        mutation
            .commit_prepared_evidence(prepared, None)
            .await
            .unwrap();
        drop(mutation);
        task.status = TaskStatus::Completed;
        task.detail = Some(serde_json::json!({
            "rejoin_obligation_id": task_id,
            "rejoin_generation": 1,
            "parent_turn_id": "turn-captured-task",
        }));
        let mut result = MessageEnvelope::new(
            "default",
            MessageKind::TaskResult,
            MessageOrigin::Task {
                task_id: task_id.into(),
            },
            AuthorityClass::RuntimeInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: "exact task completed".into(),
            },
        )
        .with_admission(
            MessageDeliverySurface::TaskRejoin,
            AdmissionContext::RuntimeOwned,
        );
        result.task_id = Some(task_id.into());
        result.work_item_id = Some(captured.id.clone());
        result.metadata = Some(serde_json::json!({
            "task_id": task.id,
            "task_kind": task.kind,
            "task_status": task.status,
            "task_summary": task.summary,
            "task_detail": task.detail,
        }));
        result_message_id = Some(result.id.clone());
        task.parent_message_id = Some(result.id.clone());
        runtime
            .commit_terminal_task_result(&task, "task_completed", &result)
            .await
            .unwrap();
        let outcome = runtime
            .register_wait_for_outcome(
                "default",
                Some(waiter.id.clone()),
                WaitForWakeKind::TaskResult,
                Some(task_id.into()),
                "wait for exact result".into(),
                None,
            )
            .await
            .unwrap();
        let crate::runtime::waiting::WaitForRegistrationOutcome::TaskResultQueued {
            wait_condition_id,
            ..
        } = outcome
        else {
            panic!("terminal task must queue its exact result");
        };
        wait_id = Some(wait_condition_id);
    }
    let blocked = runtime.latest_work_item(&waiter.id).await.unwrap().unwrap();
    if let Some(wait_id) = wait_id.as_ref() {
        // No model attempt is open in this fixture: model its committed yield.
        let mut protocol = runtime
            .inner
            .runtime_db
            .transitions()
            .load_execution_protocol_state_if_initialized("default")
            .unwrap()
            .unwrap();
        protocol.work_items.insert(
            waiter.id.clone(),
            WorkItemExecutionRecord {
                source_revision: blocked.revision,
                state: WorkItemExecutionState::Waiting {
                    generation: 1,
                    wait: WaitReference {
                        wait_id: wait_id.clone(),
                    },
                },
            },
        );
        persist_protocol_for_fixture(&runtime, &protocol)
            .await
            .unwrap();
    }

    let RunLoopPoll::Message(mut scheduled) = SchedulerDecisionExecutor::new(&runtime)
        .poll()
        .await
        .unwrap()
    else {
        panic!(
            "{kind:?} must admit its exact continuation; events={:?}",
            runtime.storage().read_recent_events(5).unwrap()
        );
    };
    let admission = scheduled.dispatch_plan.provider_admission.as_ref().unwrap();
    let protocol = runtime
        .inner
        .runtime_db
        .transitions()
        .load_execution_protocol_state_if_initialized("default")
        .unwrap()
        .unwrap();
    let committed = &protocol.attempts[&admission.attempt.attempt_id];
    assert_eq!(admission.attempt.admitted_fences, committed.admitted_fences);
    assert_eq!(admission.attempt.source, committed.source);
    assert_eq!(admission.attempt.binding, committed.binding);
    assert_eq!(
        committed.binding,
        ExecutionBinding::Agent {
            agent_id: "default".into(),
            attribution: TurnAttribution {
                work_item_id: (!matches!(kind, ContinuationDispatch::Timer))
                    .then(|| waiter.id.clone()),
                interaction_id: None,
            },
        }
    );
    assert_eq!(admission.episode().unwrap().total_requests, 0);
    let admission = scheduled.dispatch_plan.provider_admission.as_mut().unwrap();
    if matches!(fault, ContinuationDispatchFault::LocalRejection) {
        Arc::get_mut(admission)
            .expect("pre-dispatch guard has one owner")
            .attempt
            .admitted_fences
            .host_registry_revision += 1;
    }
    let admission = admission.clone();
    let cooling_deadline = if matches!(
        fault,
        ContinuationDispatchFault::LocalCooling | ContinuationDispatchFault::LocalCoolingFallback
    ) {
        // Cool the shared scope after candidate selection and request
        // construction but before the single atomic admit at dispatch.
        let lease = stale_admission::concurrent_lease(&runtime, &admission);
        let failed_at = runtime.now();
        let server_deadline = failed_at + Duration::seconds(1_508_340);
        assert!(runtime
            .runtime_db()
            .record_provider_admission_failure(
                &lease,
                &admission.candidate.rate_limit,
                ProviderCooldownPolicy::TransientQuota,
                failed_at,
                Some(server_deadline),
                &admission.candidate.model.as_string(),
            )
            .unwrap());
        let deadline = runtime
            .runtime_db()
            .provider_admission_blocked(
                std::slice::from_ref(&admission.candidate.rate_limit),
                runtime.now(),
            )
            .unwrap()
            .unwrap()
            .not_before;
        assert_eq!(
            deadline.timestamp_millis(),
            failed_at.timestamp_millis() + 900_000
        );
        if matches!(fault, ContinuationDispatchFault::LocalCoolingFallback) {
            None
        } else {
            Some(deadline)
        }
    } else {
        None
    };
    let message = scheduled.message;
    let processing_started = std::time::Instant::now();
    let result = Box::pin(runtime.process_message_with_plan_deferred(
        message.clone(),
        scheduled.dispatch_plan,
        &scheduled.scheduler_decision,
    ))
    .await;
    if matches!(fault, ContinuationDispatchFault::LocalCoolingFallback) {
        let terminal =
            result.expect("a construction-cooled primary must reselect the healthy fallback");
        assert_eq!(server.calls.load(Ordering::SeqCst), 0);
        assert_eq!(
            fallback_server
                .as_ref()
                .unwrap()
                .calls
                .load(Ordering::SeqCst),
            1
        );
        assert_eq!(admission.episode().unwrap().total_requests, 1);
        stale_admission::assert_construction_cooldown_without_provider_failure(&runtime);
        runtime
            .finish_scheduled_message_processing(
                &message,
                scheduled.running_state.current_run_id.as_deref().unwrap(),
                processing_started,
                Ok(terminal),
            )
            .await
            .unwrap();
        stale_admission::assert_result_delivered(
            &runtime,
            result_message_id.as_ref().unwrap(),
            &waiter.id,
            &captured.id,
        );
        let after = runtime.latest_work_item(&waiter.id).await.unwrap().unwrap();
        assert_eq!(after.blocked_by, blocked.blocked_by);
        assert_eq!(after.blocked_by_wait_id, blocked.blocked_by_wait_id);
        assert_eq!(after.recheck_at, blocked.recheck_at);
        return;
    }
    if let Some(mut deadline) = cooling_deadline {
        assert!(is_parked_dispatch_rejection(result.as_ref().unwrap_err()));
        let source_id = message.id.clone();
        runtime
            .finish_scheduled_message_processing(
                &message,
                scheduled.running_state.current_run_id.as_deref().unwrap(),
                processing_started,
                result,
            )
            .await
            .unwrap();
        assert_eq!(server.calls.load(Ordering::SeqCst), 0, "{kind:?}");
        let paused = runtime.agent_state().await.unwrap();
        assert!(paused.last_runtime_failure.is_none(), "{kind:?}");
        assert_eq!(paused.pending, 1, "{kind:?}");
        let turn = runtime.storage().read_recent_turns(1).unwrap().remove(0);
        assert!(turn.runtime_failure.is_none(), "{kind:?}");
        assert_eq!(
            turn.terminal.as_ref().unwrap().kind,
            crate::types::TurnTerminalKind::Interrupted
        );
        assert!(turn
            .produced_brief_ids
            .iter()
            .map(|id| runtime.storage().read_brief_by_id(id).unwrap().unwrap())
            .all(|brief| brief.kind == crate::types::BriefKind::Ack));
        assert!(runtime
            .storage()
            .read_recent_events(256)
            .unwrap()
            .iter()
            .any(|event| event.kind == "provider_dispatch_paused"
                && event.data["message_id"] == source_id));
        if let Some(id) = result_message_id.as_ref() {
            let settlement = runtime
                .runtime_db()
                .task_result_settlements()
                .latest_for_message(id)
                .unwrap()
                .unwrap();
            assert_ne!(settlement.state, TaskResultSettlementState::Settled);
            assert!(settlement.disposition.is_none());
        }
        let construction_cooling = matches!(fault, ContinuationDispatchFault::LocalCooling);
        let original_attempt = admission.attempt.clone();
        let episode_key = admission.episode_key.clone();
        let candidate = admission.candidate.clone();
        if construction_cooling {
            let wait = paused
                .provider_cooldown_wait
                .as_ref()
                .expect("saved automatic recheck");
            assert_eq!(wait.not_before, deadline);
            assert_eq!(
                wait.cause.retry_after.as_ref().unwrap().policy.as_deref(),
                Some("queue_parked")
            );
            stale_admission::assert_construction_cooldown_without_provider_failure(&runtime);
            stale_admission::assert_source_parked(
                &runtime,
                &source_id,
                &original_attempt.attempt_id,
                &waiter.id,
                wait_id.is_some(),
            );
            assert_eq!(admission.episode().unwrap().total_requests, 0);
            assert_eq!(admission.episode().unwrap().request_count, 0);
            assert_eq!(admission.episode().unwrap().candidate_cursor, 0);
            assert!(runtime
                .inner
                .agent
                .lock()
                .await
                .queue
                .peek_next_matching(|queued| queued.id == source_id)
                .is_some());
        }
        if let Some(fence) = fence {
            stale_admission::invalidate_parked_wait(
                &runtime,
                wait_id.as_ref().unwrap(),
                &episode_key,
                deadline,
                fence,
            )
            .await;
        }
        // Simulate a pre-cap writer that copied a jittered deadline into parking.
        if construction_cooling && fence.is_none() && matches!(kind, ContinuationDispatch::Timer) {
            let raw = deadline + Duration::seconds(1_508_340 - 900);
            let jittered = raw + Duration::seconds(8);
            runtime.runtime_db().transaction(|tx| {
                let mut count = 0;
                for table in ["provider_quota_incidents", "provider_route_throttle_incidents"] {
                    count += tx.execute(&format!("UPDATE {table} SET next_retry_at = ?1, server_not_before = ?2 WHERE identity_key = ?3"),
                        rusqlite::params![jittered.to_rfc3339(), raw.to_rfc3339(), candidate.rate_limit.key()])?;
                }
                assert_eq!(count, 1);
                assert_eq!(tx.execute("UPDATE provider_queue_parking SET not_before = ?1 WHERE message_id = ?2",
                    rusqlite::params![jittered.to_rfc3339(), source_id])?, 1);
                Ok(())
            }).unwrap();
            clock.advance(std::time::Duration::from_secs(60));
        }
        drop(admission);
        drop(runtime);
        let mut restored = open_runtime_with_clock(home.path(), config.clone(), clock.clone());
        if construction_cooling && fence.is_none() {
            assert_eq!(
                restored
                    .runtime_db()
                    .next_provider_queue_recheck_at("default")
                    .unwrap(),
                Some(deadline)
            );
        }
        if fence.is_some() {
            clock.advance(
                (deadline - restored.now() + Duration::seconds(1))
                    .to_std()
                    .unwrap(),
            );
            assert!(!process_next_model_input(&restored).await);
            assert_eq!(server.calls.load(Ordering::SeqCst), 0);
            assert_eq!(
                restored
                    .runtime_db()
                    .provider_recovery_episode(&episode_key)
                    .unwrap()
                    .unwrap()
                    .total_requests,
                0,
            );
            if let Some(id) = result_message_id.as_ref() {
                assert_ne!(
                    restored
                        .runtime_db()
                        .task_result_settlements()
                        .latest_for_message(id)
                        .unwrap()
                        .unwrap()
                        .state,
                    TaskResultSettlementState::Settled,
                );
            }
            return;
        }
        assert_eq!(
            restored
                .runtime_db()
                .provider_queue_parking("default", &source_id)
                .unwrap()
                .unwrap()
                .not_before,
            deadline
        );
        assert!(!process_next_model_input(&restored).await, "{kind:?}");
        if construction_cooling {
            stale_admission::assert_source_parked(
                &restored,
                &source_id,
                &original_attempt.attempt_id,
                &waiter.id,
                wait_id.is_some(),
            );
            let parking = restored
                .runtime_db()
                .provider_queue_parking("default", &source_id)
                .unwrap()
                .unwrap();
            let turns_before_due = restored.storage().read_recent_turns(20).unwrap().len();
            clock.advance(
                (deadline - restored.now() + Duration::seconds(1))
                    .to_std()
                    .unwrap(),
            );
            let crate::runtime_db::provider_admission::ProviderAdmissionReservation::Granted(probe) =
                restored
                    .runtime_db()
                    .reserve_provider_admission(&candidate.scopes, restored.now(), PROBE_LEASE)
                    .unwrap()
            else {
                panic!("another legitimate request must acquire the due probe");
            };
            let server_floor = restored.now() + Duration::minutes(20);
            assert!(restored
                .runtime_db()
                .record_provider_admission_failure(
                    &probe,
                    &candidate.connection,
                    ProviderCooldownPolicy::Transport,
                    restored.now(),
                    Some(server_floor),
                    &candidate.model.as_string(),
                )
                .unwrap());
            deadline = restored
                .runtime_db()
                .provider_admission_blocked(&candidate.scopes, restored.now())
                .unwrap()
                .unwrap()
                .not_before;
            assert!(deadline >= server_floor);
            assert!(!process_next_model_input(&restored).await);
            let extended = restored
                .runtime_db()
                .provider_queue_parking("default", &source_id)
                .unwrap()
                .unwrap();
            assert_eq!(extended.not_before, deadline);
            assert_eq!(extended.chain_fingerprint, parking.chain_fingerprint);
            assert_eq!(
                extended.episode_key, parking.episode_key,
                "cooldown extension must retain its canonical binding"
            );
            assert_eq!(
                restored.storage().read_recent_turns(20).unwrap().len(),
                turns_before_due,
                "a later authoritative cooldown must not create another zero-send turn"
            );
            assert_eq!(server.calls.load(Ordering::SeqCst), 0);
            let episode = restored
                .runtime_db()
                .provider_recovery_episode(&episode_key)
                .unwrap()
                .unwrap();
            assert_eq!(episode.total_requests, 0);
            assert_eq!(episode.request_count, 0);
            assert_eq!(episode.candidate_cursor, 0);
            drop(restored);
            restored = open_runtime_with_clock(home.path(), config.clone(), clock.clone());
            assert!(!process_next_model_input(&restored).await);
            stale_admission::assert_source_parked(
                &restored,
                &source_id,
                &original_attempt.attempt_id,
                &waiter.id,
                wait_id.is_some(),
            );
        }
        clock.advance(
            (deadline - restored.now() + Duration::seconds(1))
                .to_std()
                .unwrap(),
        );
        assert!(process_next_model_input(&restored).await, "{kind:?}");
        assert_eq!(server.calls.load(Ordering::SeqCst), 1, "{kind:?}");
        let after = restored
            .latest_work_item(&waiter.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(after.blocked_by, blocked.blocked_by);
        assert_eq!(after.blocked_by_wait_id, blocked.blocked_by_wait_id);
        assert_eq!(after.recheck_at, blocked.recheck_at);
        if matches!(kind, ContinuationDispatch::TaskResult) {
            assert_eq!(
                restored
                    .storage()
                    .latest_task_record(task_id)
                    .unwrap()
                    .unwrap()
                    .work_item_id,
                Some(captured.id.clone()),
            );
        }
        if construction_cooling {
            assert_eq!(
                restored
                    .runtime_db()
                    .provider_recovery_episode(&episode_key)
                    .unwrap()
                    .unwrap()
                    .total_requests,
                1,
                "restarts and construction-time cooldowns must not spend or refill the HTTP budget"
            );
            let old_turn = restored
                .storage()
                .read_turn_by_id(&turn.turn_id)
                .unwrap()
                .unwrap();
            assert_eq!(
                serde_json::to_value(&old_turn.terminal).unwrap(),
                serde_json::to_value(&turn.terminal).unwrap(),
                "a successful replay must not overwrite the old Interrupted terminal"
            );
            let protocol = restored
                .runtime_db()
                .transitions()
                .load_execution_protocol_state_if_initialized("default")
                .unwrap()
                .unwrap();
            assert_eq!(
                protocol.attempts[&original_attempt.attempt_id].state,
                crate::domain::execution_protocol::ExecutionAttemptState::Interrupted
            );
            if let Some(id) = result_message_id.as_ref() {
                stale_admission::assert_result_delivered(&restored, id, &waiter.id, &captured.id);
                let settled = restored
                    .runtime_db()
                    .task_result_settlements()
                    .latest_for_message(id)
                    .unwrap()
                    .unwrap();
                clock.advance(std::time::Duration::from_secs(60));
                assert!(!restored.emit_due_task_result_recovery().await.unwrap());
                drop(restored);
                restored = open_runtime_with_clock(home.path(), config, clock.clone());
                assert!(!restored.emit_due_task_result_recovery().await.unwrap());
                assert_eq!(
                    restored
                        .runtime_db()
                        .task_result_settlements()
                        .latest_for_message(id)
                        .unwrap()
                        .unwrap(),
                    settled,
                    "the original TaskResult must remain settled exactly once after restart"
                );
                assert!(restored
                    .inner
                    .agent
                    .lock()
                    .await
                    .queue
                    .peek_next_matching(|message| message.id == *id)
                    .is_none());
                assert_eq!(server.calls.load(Ordering::SeqCst), 1);
            }
        }
        return;
    }
    if matches!(fault, ContinuationDispatchFault::LocalRejection) {
        let error = result.as_ref().err().expect("local guard must reject");
        let failure = crate::runtime_error::describe_runtime_error(error);
        assert_eq!(failure.code, "provider_dispatch_rejected");
        assert!(!failure.retryable);
        runtime
            .finish_scheduled_message_processing(
                &message,
                scheduled.running_state.current_run_id.as_deref().unwrap(),
                processing_started,
                result,
            )
            .await
            .unwrap();
        let protocol = runtime
            .inner
            .runtime_db
            .transitions()
            .load_execution_protocol_state_if_initialized("default")
            .unwrap()
            .unwrap();
        assert!(
            matches!(
                &protocol.work_items[&waiter.id].state,
                WorkItemExecutionState::Runnable {
                    recovery_ref: Some(recovery_ref),
                    ..
                } if recovery_ref.starts_with("provider_dispatch_rejected")
            ),
            "pre-IO admission conflict must re-enter Runnable, not strand the waiter: {:?}",
            protocol.work_items[&waiter.id].state
        );
        let settlement = runtime
            .inner
            .runtime_db
            .task_result_settlements()
            .latest_for_message(result_message_id.as_ref().unwrap())
            .unwrap()
            .expect("local rejection must retain durable result responsibility");
        assert_ne!(settlement.state, TaskResultSettlementState::Settled);
        assert!(settlement.disposition.is_none());
        assert!(settlement.settled_at.is_none());
        let episode = admission.episode().unwrap();
        assert_eq!(episode.total_requests, 0);
        assert_eq!(episode.candidate_cursor, 0);
        assert_eq!(server.calls.load(Ordering::SeqCst), 0);
    } else {
        let terminal = result.unwrap();
        assert_eq!(
            server.calls.load(Ordering::SeqCst),
            1,
            "{kind:?}: first real dispatch must pass the guard; attempt={:?}",
            admission.attempt
        );
        assert_eq!(admission.episode().unwrap().total_requests, 1);
        runtime
            .commit_queue_terminal_settlement(
                crate::types::QueueEntryRecord {
                    message_id: message.id,
                    agent_id: message.agent_id,
                    priority: message.priority,
                    status: crate::types::QueueEntryStatus::Processed,
                    created_at: message.created_at,
                    updated_at: runtime.now(),
                },
                Vec::new(),
                true,
                Some(&terminal),
            )
            .await
            .unwrap();
        let assert_wait_generation = |generation| {
            let protocol = runtime
                .inner
                .runtime_db
                .transitions()
                .load_execution_protocol_state_if_initialized("default")
                .unwrap()
                .unwrap();
            let record = &protocol.work_items[&waiter.id];
            assert_eq!(record.source_revision, blocked.revision);
            assert_eq!(
                record.state,
                WorkItemExecutionState::Waiting {
                    generation,
                    wait: WaitReference {
                        wait_id: wait_id.clone().unwrap(),
                    },
                },
                "provider failure must retain the exact source after each hop"
            );
        };
        let failed_generation = admission.attempt.admitted_fences.work_item_generation;
        if !matches!(fault, ContinuationDispatchFault::None) {
            assert_wait_generation(failed_generation.unwrap() + 1);
        }
        if matches!(fault, ContinuationDispatchFault::HttpFailureSecondHop) {
            assert!(process_next_model_input(&runtime).await);
            assert_eq!(server.calls.load(Ordering::SeqCst), 2);
            assert_wait_generation(failed_generation.unwrap() + 2);
            assert_recovery_source_accepts_only_exact_interrupted_replay(&runtime);
        }
        let mut batchless_replay = None;
        if matches!(
            fault,
            ContinuationDispatchFault::HttpFailureInterruptedReplay
        ) {
            let RunLoopPoll::Message(recovery) = SchedulerDecisionExecutor::new(&runtime)
                .poll()
                .await
                .unwrap()
            else {
                panic!("the first HTTP failure must enqueue a real recovery");
            };
            let primary = admission.clone();
            let admission = recovery.dispatch_plan.provider_admission.as_ref().unwrap();
            let initial_attempt = admission.attempt.clone();
            let episode_key = admission.episode_key.clone();
            assert_ne!(primary.candidate.connection, admission.candidate.connection);
            // Give the previously attempted primary a later server floor through
            // a legitimate probe, after its original local cooldown expires.
            let primary_retry_at = runtime
                .runtime_db()
                .provider_admission_blocked(&primary.candidate.scopes, runtime.now())
                .unwrap()
                .unwrap()
                .not_before;
            clock.advance((primary_retry_at - runtime.now()).to_std().unwrap());
            let primary_floor = runtime.now() + Duration::minutes(20);
            let primary_lease = stale_admission::concurrent_lease(&runtime, &primary);
            assert!(runtime
                .runtime_db()
                .record_provider_admission_failure(
                    &primary_lease,
                    &primary.candidate.connection,
                    ProviderCooldownPolicy::Transport,
                    runtime.now(),
                    Some(primary_floor),
                    &primary.candidate.model.as_string(),
                )
                .unwrap());
            let fallback_floor = runtime.now() + Duration::minutes(10);
            let lease = stale_admission::concurrent_lease(&runtime, admission);
            assert!(runtime
                .runtime_db()
                .record_provider_admission_failure(
                    &lease,
                    &admission.candidate.connection,
                    ProviderCooldownPolicy::Transport,
                    runtime.now(),
                    Some(fallback_floor),
                    &admission.candidate.model.as_string(),
                )
                .unwrap());
            let deadline = runtime
                .runtime_db()
                .provider_admission_blocked(&admission.candidate.scopes, runtime.now())
                .unwrap()
                .unwrap()
                .not_before;
            assert!(deadline >= fallback_floor);
            assert!(deadline < primary_floor);
            let recovery_message = recovery.message.clone();
            let started = std::time::Instant::now();
            let result = Box::pin(runtime.process_message_with_plan_deferred(
                recovery.message,
                recovery.dispatch_plan,
                &recovery.scheduler_decision,
            ))
            .await;
            assert!(is_parked_dispatch_rejection(
                result
                    .as_ref()
                    .err()
                    .expect("cooling must stop before HTTP")
            ));
            runtime
                .finish_scheduled_message_processing(
                    &recovery_message,
                    recovery.running_state.current_run_id.as_deref().unwrap(),
                    started,
                    result,
                )
                .await
                .unwrap();
            assert_eq!(
                runtime
                    .runtime_db()
                    .queue_entries()
                    .latest(&recovery_message.id)
                    .unwrap()
                    .unwrap()
                    .status,
                crate::types::QueueEntryStatus::Interrupted
            );
            assert_eq!(server.calls.load(Ordering::SeqCst), 1);
            let interrupted = runtime
                .storage()
                .read_recent_turns(8)
                .unwrap()
                .into_iter()
                .find(|turn| {
                    turn.trigger
                        .as_ref()
                        .and_then(|trigger| trigger.message_id.as_deref())
                        == Some(recovery_message.id.as_str())
                })
                .unwrap();
            assert_eq!(
                interrupted.terminal.as_ref().unwrap().kind,
                crate::types::TurnTerminalKind::Interrupted
            );
            assert!(interrupted.runtime_failure.is_none());
            assert!(runtime
                .agent_state()
                .await
                .unwrap()
                .last_runtime_failure
                .is_none());
            assert!(runtime
                .storage()
                .read_recent_events(256)
                .unwrap()
                .iter()
                .any(|event| event.kind == "provider_dispatch_paused"
                    && event.data["message_id"] == recovery_message.id));
            assert_eq!(
                runtime
                    .runtime_db()
                    .provider_queue_parking("default", &recovery_message.id)
                    .unwrap()
                    .unwrap()
                    .not_before,
                deadline
            );
            assert!(
                runtime
                    .inner
                    .agent
                    .lock()
                    .await
                    .queue
                    .peek_next_matching(|message| message.id == recovery_message.id)
                    .is_some(),
                "parked Interrupted recovery must retain its live queue input"
            );
            clock.advance(
                (deadline - runtime.now() + Duration::seconds(1))
                    .to_std()
                    .unwrap(),
            );
            let RunLoopPoll::Message(replay) = SchedulerDecisionExecutor::new(&runtime)
                .poll()
                .await
                .unwrap()
            else {
                panic!("the same recovery must reenter after cooling");
            };
            assert_eq!(
                replay.message.id,
                recovery_message.id,
                "interrupted recovery must retain its source; events={:?}",
                runtime
                    .storage()
                    .read_recent_events(100)
                    .unwrap()
                    .into_iter()
                    .filter(|event| {
                        event.kind == "scheduler_diagnostic"
                            || event.kind == "scheduler_decision"
                            || event.kind == "provider_dispatch_rejected"
                    })
                    .map(|event| (event.kind, event.data))
                    .collect::<Vec<_>>()
            );
            let admission = replay.dispatch_plan.provider_admission.as_ref().unwrap();
            assert_eq!(admission.episode_key, episode_key);
            assert_eq!(
                admission.attempt.recovery_of_attempt_id.as_deref(),
                Some(initial_attempt.attempt_id.as_str())
            );
            assert_eq!(admission.episode().unwrap().total_requests, 1);
            let replay_generation = admission
                .attempt
                .admitted_fences
                .work_item_generation
                .unwrap();
            let replay_attempt_id = admission.attempt.attempt_id.clone();
            let result = Box::pin(runtime.process_message_with_plan_deferred(
                replay.message.clone(),
                replay.dispatch_plan,
                &replay.scheduler_decision,
            ))
            .await;
            let terminal = result.as_ref().unwrap();
            assert_eq!(
                terminal.turn_record.replay.as_ref().unwrap().source_turn_id,
                interrupted.turn_id
            );
            let replay_turn_id = terminal.turn_record.turn_id.clone();
            assert_eq!(server.calls.load(Ordering::SeqCst), 2);
            runtime
                .finish_scheduled_message_processing(
                    &replay.message,
                    replay.running_state.current_run_id.as_deref().unwrap(),
                    std::time::Instant::now(),
                    result,
                )
                .await
                .unwrap();
            if matches!(kind, ContinuationDispatch::TimerWait) {
                batchless_replay = Some((replay_attempt_id, replay_turn_id));
            }
            assert_wait_generation(replay_generation + 1);
            let after = runtime.latest_work_item(&waiter.id).await.unwrap().unwrap();
            assert_eq!(after.blocked_by, blocked.blocked_by);
            assert_eq!(after.blocked_by_wait_id, blocked.blocked_by_wait_id);
            assert_eq!(after.recheck_at, blocked.recheck_at);
        }
        if let ContinuationDispatchFault::HttpFailureWithAuthority(change) = fault {
            let mut protocol = runtime
                .inner
                .runtime_db
                .transitions()
                .load_execution_protocol_state_if_initialized("default")
                .unwrap()
                .unwrap();
            let record = protocol.work_items.get_mut(&waiter.id).unwrap();
            let generation = record.generation() + 1;
            record.state = match change {
                RecoveryAuthorityChange::Paused => WorkItemExecutionState::Paused {
                    generation,
                    reason: "operator paused after provider failure".into(),
                },
                RecoveryAuthorityChange::Runnable => WorkItemExecutionState::Runnable {
                    generation,
                    recovery_ref: Some("reentry-after-provider-failure".into()),
                },
                RecoveryAuthorityChange::Terminal => WorkItemExecutionState::Terminal {
                    generation,
                    completion: "completed-after-provider-failure".into(),
                },
                RecoveryAuthorityChange::ReplacedWait => WorkItemExecutionState::Waiting {
                    generation,
                    wait: WaitReference {
                        wait_id: "replacement-wait".into(),
                    },
                },
            };
            persist_protocol_for_fixture(&runtime, &protocol)
                .await
                .unwrap();
        }
        if matches!(
            fault,
            ContinuationDispatchFault::HttpFailure
                | ContinuationDispatchFault::HttpFailureSecondHop
                | ContinuationDispatchFault::HttpFailureInterruptedReplay
                | ContinuationDispatchFault::HttpFailureWithAuthority(_)
        ) {
            server.healthy.store(true, Ordering::SeqCst);
            let should_recover = matches!(
                fault,
                ContinuationDispatchFault::HttpFailure
                    | ContinuationDispatchFault::HttpFailureSecondHop
                    | ContinuationDispatchFault::HttpFailureInterruptedReplay
            );
            let pending_recovery_message = runtime
                .inner
                .agent
                .lock()
                .await
                .queue
                .peek_next_matching(
                    crate::runtime::turn::TurnModelSelection::message_has_provider_recovery_provenance,
                )
                .cloned();
            if matches!(
                fault,
                ContinuationDispatchFault::HttpFailureInterruptedReplay
            ) {
                // The replay's HTTP failure starts a new cooldown even though
                // the test server is now healthy.
                assert!(!process_next_model_input(&runtime).await);
                assert_eq!(server.calls.load(Ordering::SeqCst), 2);
                assert_eq!(admission.episode().unwrap().total_requests, 2);
                let parked = runtime
                    .runtime_db()
                    .provider_queue_parking(
                        "default",
                        &pending_recovery_message.as_ref().unwrap().id,
                    )
                    .unwrap()
                    .expect("the next recovery must wait for its policy deadline");
                assert!(parked.not_before > runtime.now());
                clock.advance(
                    (parked.not_before - runtime.now() + Duration::seconds(1))
                        .to_std()
                        .unwrap(),
                );
            }
            assert_eq!(
                process_next_model_input(&runtime).await,
                should_recover,
                "recovery must follow the current exact continuation authority ({fault:?}); events={:?}; recovery_diagnostics={}",
                runtime.storage().read_recent_events(10).unwrap(),
                {
                    let protocol = runtime
                        .inner
                        .runtime_db
                        .transitions()
                        .load_execution_protocol_state_if_initialized("default");
                    let latest_work = runtime
                        .latest_work_item(&waiter.id)
                        .await
                        .map(|work| work.map(|work| (work.revision, work.blocked_by_wait_id)));
                    let recovery = match (&protocol, &pending_recovery_message) {
                        (Ok(Some(protocol)), Some(message)) => Some(
                            crate::runtime::provider_recovery::resolve(
                                runtime.storage(),
                                message,
                                protocol,
                            )
                            .map(|source| {
                                let wait_id = source.exact_wait_id().map(str::to_owned);
                                (
                                    source.predecessor.attempt_id,
                                    source.predecessor.admitted_fences,
                                    wait_id,
                                )
                            })
                            .map_err(|error| format!("{error:#}")),
                        ),
                        _ => None,
                    };
                    format!(
                        "canonical_work={:?}; latest_work_revision_wait={latest_work:?}; recovery_message={:?}; resolve_predecessor_fences_wait={recovery:?}",
                        protocol.as_ref().map(|protocol| {
                            protocol
                                .as_ref()
                                .and_then(|protocol| protocol.work_items.get(&waiter.id))
                        }),
                        pending_recovery_message.as_ref().map(|message| &message.id),
                    )
                }
            );
            assert_eq!(
                server.calls.load(Ordering::SeqCst),
                1 + usize::from(matches!(
                    fault,
                    ContinuationDispatchFault::HttpFailureSecondHop
                        | ContinuationDispatchFault::HttpFailureInterruptedReplay
                )) + usize::from(should_recover)
            );
            if let Some((replay_attempt_id, replay_turn_id)) = batchless_replay {
                // Check after the next Turn has settled, outside any transient
                // execution binding that could independently prove the replay.
                assert_batchless_replay_cold_edge(&runtime, &replay_attempt_id, &replay_turn_id)
                    .await
                    .unwrap();
            }
        }
    }
    let after = runtime.latest_work_item(&waiter.id).await.unwrap().unwrap();
    assert_eq!(after.blocked_by, blocked.blocked_by);
    assert_eq!(after.blocked_by_wait_id, blocked.blocked_by_wait_id);
    assert_eq!(after.recheck_at, blocked.recheck_at);
    if matches!(kind, ContinuationDispatch::TaskResult) {
        assert_eq!(
            runtime
                .storage()
                .latest_task_record(task_id)
                .unwrap()
                .unwrap()
                .work_item_id,
            Some(captured.id),
            "the waiter must not migrate the captured task owner"
        );
    }
    if matches!(fault, ContinuationDispatchFault::LocalRejection) {
        let turns = runtime.storage().read_recent_turns(20).unwrap().len();
        drop(admission);
        drop(runtime);
        let restored = open_runtime_with_clock(home.path(), config, clock.clone());
        let settlement = restored
            .inner
            .runtime_db
            .task_result_settlements()
            .latest_for_message(result_message_id.as_ref().unwrap())
            .unwrap()
            .expect("restart must retain the undelivered task result");
        assert_ne!(settlement.state, TaskResultSettlementState::Settled);
        assert!(settlement.disposition.is_none());
        assert!(settlement.recovery_paused_at.is_some());
        assert_eq!(
            settlement.deferred_reason.as_deref(),
            Some("provider_dispatch_rejected")
        );
        for _ in 0..5 {
            clock.advance(std::time::Duration::from_secs(2));
            if let RunLoopPoll::Message(unexpected) = SchedulerDecisionExecutor::new(&restored)
                .poll()
                .await
                .unwrap()
            {
                assert_ne!(
                    unexpected.message.id,
                    *result_message_id.as_ref().unwrap(),
                    "local rejection must not replay the paused task result"
                );
                assert_eq!(unexpected.message.task_id, None);
                assert_eq!(unexpected.message.kind, MessageKind::SystemTick);
                let work_item_id = unexpected
                    .message
                    .metadata
                    .as_ref()
                    .and_then(|metadata| metadata.get("work_queue"))
                    .and_then(|work_queue| work_queue.get("work_item_id"))
                    .and_then(serde_json::Value::as_str);
                assert!(
                    work_item_id == settlement.work_item_id.as_deref()
                        || work_item_id == Some(waiter.id.as_str()),
                    "only ordinary work-queue ticks may run, got {work_item_id:?}"
                );
            }
        }
        let after_poll = restored
            .inner
            .runtime_db
            .task_result_settlements()
            .latest_for_message(result_message_id.as_ref().unwrap())
            .unwrap()
            .unwrap();
        assert_eq!(after_poll.state, settlement.state);
        assert_eq!(after_poll.recovery_paused_at, settlement.recovery_paused_at);
        assert_eq!(after_poll.recovery_attempts, settlement.recovery_attempts);
        assert!(after_poll.next_recheck_at.is_none());
        assert_eq!(
            restored.storage().read_recent_turns(20).unwrap().len(),
            turns
        );
        assert_eq!(server.calls.load(Ordering::SeqCst), 0);
    }
}

async fn assert_batchless_replay_cold_edge(
    runtime: &RuntimeHandle,
    replay_attempt_id: &str,
    replay_turn_id: &str,
) -> Result<()> {
    use crate::runtime::resident_input_evidence::{InputEvidenceFamily, InputEvidenceKey};
    use crate::runtime_db::input_evidence_snapshot::{
        load_input_evidence_snapshot_tx, InputEvidenceBootstrapSnapshot, InputEvidenceLoadRequest,
    };
    use rusqlite::params;

    let scope = runtime.begin_mutation().await?.input_evidence_scope();
    runtime.runtime_db().transaction(|tx| {
        let successor: String = tx.query_row(
            "SELECT successor_message_id FROM provider_recovery_successors
              WHERE agent_id=?1 AND source_turn_id=?2",
            params![scope.agent_id, replay_turn_id],
            |row| row.get(0),
        )?;
        let turn: crate::types::TurnRecord = serde_json::from_str(&tx.query_row::<String, _, _>(
            "SELECT payload_json FROM turn_records WHERE agent_id=?1 AND turn_id=?2",
            params![scope.agent_id, replay_turn_id],
            |row| row.get(0),
        )?)?;
        assert!(turn.idle_input_batch.is_none() && turn.live_input_batches.is_empty());
        let bound_turn: Option<String> = tx.query_row(
            "SELECT json_extract(payload_json,'$.current_execution_binding.turn_id')
               FROM agent_states WHERE agent_id=?1",
            [&scope.agent_id],
            |row| row.get(0),
        )?;
        assert_ne!(bound_turn.as_deref(), Some(replay_turn_id));
        let attempt_key = InputEvidenceKey::new(InputEvidenceFamily::Attempt, replay_attempt_id);
        let turn_key = InputEvidenceKey::new(InputEvidenceFamily::Turn, replay_turn_id);
        let request = InputEvidenceLoadRequest {
            query: None,
            windows: Vec::new(),
            mandatory_roots: [attempt_key.clone()].into(),
            interrupted_sources: Default::default(),
            selected_completion_brief_ids: Default::default(),
            record_limit: 64,
            byte_limit: 1024 * 1024,
        };
        let exact_edge = || -> Result<bool> {
            let InputEvidenceBootstrapSnapshot::Current(snapshot) =
                load_input_evidence_snapshot_tx(tx, &scope, &request)?
            else {
                anyhow::bail!("expected a current evidence snapshot");
            };
            let captured = snapshot.resident.capture()?;
            let record = captured
                .records
                .iter()
                .find(|record| record.locator.key == attempt_key)
                .expect("mandatory replay Attempt");
            Ok(record
                .attempt_turn_keys
                .as_ref()
                .expect("Attempt Turn observations")
                .contains(&turn_key))
        };
        assert!(exact_edge()?, "processed settlement proves the replay Turn");

        for (sql, failure) in [
            (
                "DELETE FROM provider_recovery_successors
                  WHERE agent_id=?1 AND successor_message_id=?2",
                "missing durable successor edge",
            ),
            (
                "UPDATE messages SET identity_incarnation=identity_incarnation+1
                  WHERE agent_id=?1 AND evidence_id=?2",
                "foreign successor evidence",
            ),
        ] {
            tx.execute_batch("SAVEPOINT replay_cold_edge_fixture")?;
            assert_eq!(tx.execute(sql, params![scope.agent_id, successor])?, 1);
            let result = exact_edge();
            tx.execute_batch(
                "ROLLBACK TO replay_cold_edge_fixture; RELEASE replay_cold_edge_fixture",
            )?;
            assert!(!result?, "{failure} qualified replay");
        }
        Ok(())
    })
}

fn assert_recovery_source_accepts_only_exact_interrupted_replay(runtime: &RuntimeHandle) {
    use crate::{
        domain::execution_protocol::{ExecutionAttemptState, ExecutionSourceIdentity},
        types::{TurnReplayProvenance, TurnTerminalKind},
    };

    let mut protocol = runtime
        .inner
        .runtime_db
        .transitions()
        .load_execution_protocol_state_if_initialized("default")
        .unwrap()
        .unwrap();
    let initial = protocol
        .attempts
        .values()
        .find(|attempt| {
            matches!(
                attempt.source.identity,
                ExecutionSourceIdentity::RuntimeRecovery { .. }
            )
        })
        .unwrap()
        .clone();
    let message = runtime
        .storage()
        .read_message_by_id(initial.source_message_id.as_deref().unwrap())
        .unwrap()
        .unwrap();
    let source =
        crate::runtime::provider_recovery::resolve(runtime.storage(), &message, &protocol).unwrap();
    let turn = runtime
        .storage()
        .read_recent_turns(8)
        .unwrap()
        .into_iter()
        .find(|turn| {
            turn.trigger
                .as_ref()
                .and_then(|trigger| trigger.message_id.as_deref())
                == Some(message.id.as_str())
        })
        .unwrap();
    assert!(source
        .matches_attempt(&message, &turn, &initial, &protocol, |id| {
            runtime.storage().read_turn_by_id(id)
        })
        .unwrap());

    let mut interrupted = turn.clone();
    interrupted.terminal.as_mut().unwrap().kind = TurnTerminalKind::Interrupted;
    protocol
        .attempts
        .get_mut(&initial.attempt_id)
        .unwrap()
        .state = ExecutionAttemptState::Interrupted;
    let mut replay = turn.clone();
    replay.turn_id = "exact-recovery-replay-turn".into();
    replay.replay = Some(TurnReplayProvenance {
        source_message_id: message.id.clone(),
        source_turn_id: turn.turn_id.clone(),
        reason: "interrupted_queue_claim_reentry".into(),
        prior_terminal: interrupted.terminal.clone(),
    });
    let mut successor = initial.clone();
    successor.attempt_id = "exact-recovery-replay-attempt".into();
    successor.recovery_of_attempt_id = Some(initial.attempt_id.clone());
    successor.state = ExecutionAttemptState::Open;
    assert!(!source.is_initial_attempt(&message, &successor));
    assert!(source
        .matches_attempt(&message, &replay, &successor, &protocol, |_| {
            Ok(Some(interrupted.clone()))
        })
        .unwrap());
    for mutation in 0..5 {
        let mut changed = protocol.clone();
        let mut changed_replay = replay.clone();
        let mut changed_source = source.clone();
        match mutation {
            0 => {
                changed.attempts.get_mut(&initial.attempt_id).unwrap().state =
                    ExecutionAttemptState::Settled;
            }
            1 => {
                changed
                    .attempts
                    .get_mut(&initial.attempt_id)
                    .unwrap()
                    .source
                    .generation += 1
            }
            2 => changed_replay.replay.as_mut().unwrap().reason = "unrelated-replay".into(),
            3 => changed_source.predecessor.attempt_id = "unrelated-ancestor".into(),
            4 => {
                changed
                    .attempts
                    .get_mut(&initial.attempt_id)
                    .unwrap()
                    .recovery_of_attempt_id = Some(initial.attempt_id.clone());
            }
            _ => unreachable!(),
        }
        assert!(
            !changed_source
                .matches_attempt(&message, &changed_replay, &successor, &changed, |_| {
                    Ok(Some(interrupted.clone()))
                })
                .unwrap(),
            "unproven replay mutation {mutation} must be rejected"
        );
    }
    assert!(!source
        .matches_attempt(&message, &replay, &successor, &protocol, |_| {
            Ok(Some(turn.clone()))
        })
        .unwrap());
}

#[tokio::test]
async fn healthy_responses_do_not_apply_a_global_three_request_limit() {
    let (_home, runtime) = runtime();
    runtime.enqueue(operator()).await.unwrap();
    let RunLoopPoll::Message(scheduled) = SchedulerDecisionExecutor::new(&runtime)
        .poll()
        .await
        .unwrap()
    else {
        panic!("healthy input")
    };
    let admission = scheduled.dispatch_plan.provider_admission.unwrap();
    for _ in 0..5 {
        admission.before_dispatch().unwrap();
        admission
            .after_response(&Ok(ProviderTurnResponse {
                normalized_token_usage: None,
                blocks: vec![ModelBlock::Text {
                    text: "usable".into(),
                }],
                stop_reason: None,
                input_tokens: 0,
                output_tokens: 0,
                cache_usage: None,
                provider_message_id: None,
                provider_request_id: None,
                request_diagnostics: None,
            }))
            .unwrap();
    }
    assert_eq!(admission.episode().unwrap().total_requests, 5);
    assert_eq!(
        admission.episode().unwrap().state,
        ProviderRecoveryBudgetState::Resolved
    );
    let _request = ProviderTurnRequest::plain("local preflight", Vec::new(), Vec::new());
    assert_eq!(admission.episode().unwrap().total_requests, 5);
}

#[tokio::test]
async fn concurrent_healthy_success_keeps_pre_turn_reservation_dispatchable() {
    use crate::runtime_db::provider_admission::ProviderAdmissionReservation;
    let (_home, runtime) = runtime();
    runtime.enqueue(operator()).await.unwrap();
    let RunLoopPoll::Message(scheduled) = SchedulerDecisionExecutor::new(&runtime)
        .poll()
        .await
        .unwrap()
    else {
        panic!("healthy input")
    };
    let admission = scheduled.dispatch_plan.provider_admission.unwrap();
    let ProviderAdmissionReservation::Granted(other) = runtime
        .inner
        .runtime_db
        .reserve_provider_admission(&admission.candidate.scopes, runtime.now(), PROBE_LEASE)
        .unwrap()
    else {
        panic!("concurrent healthy request")
    };
    assert_eq!(
        runtime
            .inner
            .runtime_db
            .record_provider_admission_success(&other, runtime.now())
            .unwrap(),
        0
    );
    admission.before_dispatch().unwrap();
    assert_eq!(admission.episode().unwrap().total_requests, 1);
}

#[tokio::test]
async fn scarce_operator_probe_skips_auxiliary_until_usable_model_response() {
    use crate::runtime_db::provider_admission::ProviderAdmissionReservation;
    let (_home, runtime) = runtime();
    let chain = runtime
        .provider_admission_chain(&runtime.agent_state().await.unwrap())
        .unwrap()
        .unwrap();
    for candidate in chain.candidates {
        let ProviderAdmissionReservation::Granted(lease) = runtime
            .inner
            .runtime_db
            .reserve_provider_admission(&candidate.scopes, runtime.now(), PROBE_LEASE)
            .unwrap()
        else {
            panic!("initially healthy")
        };
        runtime
            .inner
            .runtime_db
            .record_provider_admission_failure(
                &lease,
                candidate.quota.as_ref().unwrap(),
                ProviderCooldownPolicy::HardQuota,
                runtime.now(),
                None,
                &candidate.model.as_string(),
            )
            .unwrap();
    }
    runtime.enqueue(operator()).await.unwrap();
    let RunLoopPoll::Message(scheduled) = SchedulerDecisionExecutor::new(&runtime)
        .poll()
        .await
        .unwrap()
    else {
        panic!("operator policy probe")
    };
    let admission = scheduled.dispatch_plan.provider_admission.unwrap();
    assert!(!admission.allows_auxiliary_dispatch().unwrap());
    assert_eq!(admission.episode().unwrap().total_requests, 0);
    admission.before_dispatch().unwrap();
    let response = ProviderTurnResponse {
        normalized_token_usage: None,
        blocks: vec![ModelBlock::Text {
            text: "usable".into(),
        }],
        stop_reason: None,
        input_tokens: 0,
        output_tokens: 0,
        cache_usage: None,
        provider_message_id: None,
        provider_request_id: None,
        request_diagnostics: None,
    };
    admission.after_request(Ok(Some(&response))).unwrap();
    assert!(admission.allows_auxiliary_dispatch().unwrap());
    assert_eq!(admission.episode().unwrap().total_requests, 1);
}

#[tokio::test]
async fn declared_auth_refresh_settles_auth_rejection_without_candidate_consumption() {
    use crate::provider::{
        provider_transport_error_with_code, ProviderFailureClassification, ProviderFailureKind,
        RetryDisposition,
    };
    let (_home, runtime) = runtime();
    runtime.enqueue(operator()).await.unwrap();
    let RunLoopPoll::Message(scheduled) = SchedulerDecisionExecutor::new(&runtime)
        .poll()
        .await
        .unwrap()
    else {
        panic!("healthy input")
    };
    let admission = scheduled.dispatch_plan.provider_admission.unwrap();
    let auth_rejection = || {
        provider_transport_error_with_code(
            ProviderFailureClassification {
                kind: ProviderFailureKind::AuthError,
                disposition: RetryDisposition::FailFast,
            },
            None,
            Some(401),
            None,
            "expired bearer token",
        )
    };
    admission.declare_auth_refreshable_dispatch();
    admission.before_dispatch().unwrap();
    admission.after_request(Err(&auth_rejection())).unwrap();
    // The refreshed resend stays dispatchable in this turn: no cooldown and
    // the episode resolved instead of consuming the candidate.
    assert!(runtime
        .runtime_db()
        .provider_admission_blocked(&admission.candidate.scopes, runtime.now())
        .unwrap()
        .is_none());
    assert_eq!(
        admission.episode().unwrap().state,
        ProviderRecoveryBudgetState::Resolved
    );
    admission.before_dispatch().unwrap();
    admission.after_request(Err(&auth_rejection())).unwrap();
    // Without the declaration the same rejection is candidate fatal again.
    assert!(runtime
        .runtime_db()
        .provider_admission_blocked(&admission.candidate.scopes, runtime.now())
        .unwrap()
        .is_some());
}

#[test]
fn real_http_operator_compaction_settles_model_before_auxiliary_request() {
    run_guarded_openai_scenario(GuardedOpenAiCase::Compact);
}

#[test]
fn real_http_operator_lossless_replay_settles_rejected_continuation() {
    run_guarded_openai_scenario(GuardedOpenAiCase::Replay);
}

#[test]
fn real_http_unsupported_compact_endpoint_keeps_candidate_usable() {
    run_guarded_openai_scenario(GuardedOpenAiCase::CompactUnsupported);
}

#[test]
fn real_http_pre_compact_failure_keeps_typed_transport_error_and_charge() {
    run_guarded_openai_scenario(GuardedOpenAiCase::PreCompactFailure);
}

#[test]
fn real_http_post_compact_admission_race_preserves_usable_model_response() {
    run_guarded_openai_scenario(GuardedOpenAiCase::PostCompactRace);
}

#[derive(Clone, Copy)]
enum GuardedOpenAiCase {
    Compact,
    CompactUnsupported,
    Replay,
    PreCompactFailure,
    PostCompactRace,
}

fn run_guarded_openai_scenario(case: GuardedOpenAiCase) {
    std::thread::Builder::new()
        .stack_size(8 * 1024 * 1024)
        .spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(guarded_openai_scenario(case));
        })
        .unwrap()
        .join()
        .unwrap();
}

async fn guarded_openai_scenario(case: GuardedOpenAiCase) {
    use crate::provider::{
        AgentProvider, ContinuationScopeId, ConversationMessage, OpenAiProvider,
    };
    use axum::{http::StatusCode, response::IntoResponse, routing::post, Json, Router};
    use std::sync::atomic::{AtomicUsize, Ordering};

    let sends = Arc::new(AtomicUsize::new(0));
    let compactions = Arc::new(AtomicUsize::new(0));
    let rejected = Arc::new(AtomicUsize::new(0));
    let compact = !matches!(case, GuardedOpenAiCase::Replay);
    let pre_failure = matches!(case, GuardedOpenAiCase::PreCompactFailure);
    let race = matches!(case, GuardedOpenAiCase::PostCompactRace);
    let unsupported_compact = matches!(case, GuardedOpenAiCase::CompactUnsupported);
    type ConcurrentFailure = (
        RuntimeDb,
        ProviderAdmissionLease,
        ProviderAdmissionScope,
        DateTime<Utc>,
    );
    let pending_failure = Arc::new(Mutex::<Option<ConcurrentFailure>>::new(None));
    let concurrent_failure = pending_failure.clone();
    let (observed, compacted, rejections) = (sends.clone(), compactions.clone(), rejected.clone());
    let app = Router::new().fallback(post(
        move |uri: axum::http::Uri, Json(body): Json<serde_json::Value>| {
            let (observed, compacted, rejections) =
                (observed.clone(), compacted.clone(), rejections.clone());
            let concurrent_failure = concurrent_failure.clone();
            async move {
                let number = observed.fetch_add(1, Ordering::SeqCst);
                if uri.path().ends_with("/compact") {
                    compacted.fetch_add(1, Ordering::SeqCst);
                    if pre_failure {
                        return (StatusCode::SERVICE_UNAVAILABLE, "planned compact outage").into_response();
                    }
                    if unsupported_compact {
                        return (StatusCode::NOT_FOUND, "compact endpoint absent").into_response();
                    }
                    return Json(serde_json::json!({
                        "output": [{"type": "compaction_summary", "encrypted_content": "opaque"}]
                    }))
                    .into_response();
                }
                if !compact && body.get("previous_response_id").is_some() {
                    rejections.fetch_add(1, Ordering::SeqCst);
                    return (StatusCode::BAD_REQUEST, "continuation rejected").into_response();
                }
                if let Some((db, lease, scope, now)) = concurrent_failure.lock().unwrap().take() {
                    assert!(db.record_provider_admission_failure(
                        &lease, &scope, ProviderCooldownPolicy::Transport,
                        now, None, "concurrent/request",
                    ).unwrap());
                }
                Json(serde_json::json!({
                    "id": format!("resp-{number}"), "object": "response", "status": "completed",
                    "output": [{"type": "message", "role": "assistant",
                        "content": [{"type": "output_text", "text": "usable"}]}],
                    "usage": {"input_tokens": if pre_failure { 1 } else { 2048 }, "output_tokens": 1}
                }))
                .into_response()
            }
        },
    ));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let (_home, runtime) = runtime_with_urls([&url, "http://127.0.0.1:1"]);
    runtime.enqueue(operator()).await.unwrap();
    let RunLoopPoll::Message(scheduled) = SchedulerDecisionExecutor::new(&runtime)
        .poll()
        .await
        .unwrap()
    else {
        panic!("healthy operator input")
    };
    let admission = scheduled.dispatch_plan.provider_admission.unwrap();
    if race {
        use crate::runtime_db::provider_admission::ProviderAdmissionReservation;
        let db = runtime.runtime_db().clone();
        let ProviderAdmissionReservation::Granted(lease) = db
            .reserve_provider_admission(&admission.candidate.scopes, runtime.now(), PROBE_LEASE)
            .unwrap()
        else {
            panic!("concurrent healthy request")
        };
        *pending_failure.lock().unwrap() = Some((
            db,
            lease,
            admission.candidate.request.clone(),
            runtime.now(),
        ));
    }
    let mut config = runtime
        .inner
        .config_snapshot
        .load()
        .provider_reconfig
        .as_ref()
        .unwrap()
        .config
        .clone();
    if compact {
        config.validated_model_overrides.insert(
            crate::config::ModelRef::parse("openai/gpt-5.4").unwrap(),
            crate::model_catalog::ModelRuntimeOverride {
                prompt_budget_estimated_tokens: Some(256),
                compaction_trigger_estimated_tokens: Some(128),
                compaction_keep_recent_estimated_tokens: Some(32),
                ..Default::default()
            },
        );
    }
    let provider = OpenAiProvider::from_config(&config, "gpt-5.4").unwrap();
    let mut request = ProviderTurnRequest::plain(
        "local test",
        vec![ConversationMessage::UserText(if compact && !pre_failure {
            "context ".repeat(1024)
        } else {
            "hello".into()
        })],
        Vec::new(),
    );
    request.continuation_scope_id = ContinuationScopeId::new("guard-aware-http");
    request.dispatch_guard = Some(admission.clone());
    let first = provider.complete_turn(request.clone()).await.unwrap();
    assert!(first
        .blocks
        .iter()
        .any(|block| matches!(block, ModelBlock::Text { text } if text == "usable")));
    if race {
        assert_eq!(sends.load(Ordering::SeqCst), 1);
        assert_eq!(compactions.load(Ordering::SeqCst), 0);
        assert_eq!(admission.episode().unwrap().total_requests, 1);
        assert!(runtime
            .runtime_db()
            .provider_admission_blocked(&admission.candidate.scopes, runtime.now())
            .unwrap()
            .is_some());
        server.abort();
        return;
    }
    request.conversation.extend([
        ConversationMessage::AssistantBlocks(first.blocks),
        ConversationMessage::UserText(if pre_failure {
            "context ".repeat(1024)
        } else {
            "continue".into()
        }),
    ]);
    let second_result = provider.complete_turn(request).await;
    if pre_failure {
        let error = second_result.unwrap_err();
        assert_eq!(
            classify_provider_error(&error).kind,
            ProviderFailureKind::ServerError
        );
        assert_eq!(
            provider_transport_diagnostics(&error).unwrap().status,
            Some(503)
        );
        assert_eq!(sends.load(Ordering::SeqCst), 2);
        assert_eq!(compactions.load(Ordering::SeqCst), 1);
        let episode = admission.episode().unwrap();
        assert_eq!((episode.total_requests, episode.request_count), (2, 1));
        assert_ne!(episode.state, ProviderRecoveryBudgetState::Resolved);
        assert!(runtime
            .runtime_db()
            .provider_admission_blocked(&admission.candidate.scopes, runtime.now())
            .unwrap()
            .is_some());
        server.abort();
        return;
    }
    let second = second_result.unwrap();
    assert!(second
        .blocks
        .iter()
        .any(|block| matches!(block, ModelBlock::Text { text } if text == "usable")));
    if compact {
        assert!(compactions.load(Ordering::SeqCst) >= 1);
        assert_eq!(rejected.load(Ordering::SeqCst), 0);
    } else {
        assert_eq!(compactions.load(Ordering::SeqCst), 0);
        assert_eq!(rejected.load(Ordering::SeqCst), 1);
        assert_eq!(sends.load(Ordering::SeqCst), 3);
    }
    if unsupported_compact {
        // The 404 compact probe is adapter-correctable: no cooldown may
        // remain on the candidate scopes after the turn.
        assert!(runtime
            .runtime_db()
            .provider_admission_blocked(&admission.candidate.scopes, runtime.now())
            .unwrap()
            .is_none());
    }
    let episode = admission.episode().unwrap();
    assert_eq!(episode.total_requests, sends.load(Ordering::SeqCst) as i64);
    assert_eq!(episode.state, ProviderRecoveryBudgetState::Resolved);
    server.abort();
}

struct OutageServer {
    url: String,
    calls: Arc<std::sync::atomic::AtomicUsize>,
    healthy: Arc<std::sync::atomic::AtomicBool>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for OutageServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl OutageServer {
    async fn start(server_deadline: bool) -> Self {
        Self::start_with_status(server_deadline, axum::http::StatusCode::SERVICE_UNAVAILABLE).await
    }

    async fn start_with_status(
        server_deadline: bool,
        failure_status: axum::http::StatusCode,
    ) -> Self {
        use axum::{
            http::{StatusCode, Uri},
            routing::post,
            Json, Router,
        };
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        let calls = Arc::new(AtomicUsize::new(0));
        let observed = calls.clone();
        let healthy = Arc::new(AtomicBool::new(false));
        let available = healthy.clone();
        let app = Router::new().fallback(post(move |uri: Uri| {
            let observed = observed.clone();
            let available = available.clone();
            async move {
                observed.fetch_add(1, Ordering::SeqCst);
                if available.load(Ordering::SeqCst) {
                    let body = if uri.path().ends_with("/messages") {
                        serde_json::json!({
                            "id": "msg-restored", "type": "message", "role": "assistant",
                            "model": "claude-sonnet-4-6", "stop_reason": "end_turn",
                            "content": [{"type": "text", "text": "restored"}],
                            "usage": {"input_tokens": 1, "output_tokens": 1}
                        })
                    } else {
                        serde_json::json!({
                            "id": "resp-restored", "object": "response", "status": "completed",
                            "output": [{"type": "message", "role": "assistant",
                                "content": [{"type": "output_text", "text": "restored"}]}],
                            "usage": {"input_tokens": 1, "output_tokens": 1}
                        })
                    };
                    return (StatusCode::OK, [("retry-after", "0")], Json(body));
                }
                (
                    failure_status,
                    [(
                        "retry-after",
                        if !server_deadline {
                            "0"
                        } else if failure_status == StatusCode::TOO_MANY_REQUESTS {
                            "1508340"
                        } else {
                            "3600"
                        },
                    )],
                    Json(serde_json::json!({
                        "error": { "message": "planned local outage" }
                    })),
                )
            }
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self {
            url,
            calls,
            healthy,
            task,
        }
    }
}

async fn process_next_model_input(runtime: &RuntimeHandle) -> bool {
    let RunLoopPoll::Message(scheduled) = SchedulerDecisionExecutor::new(runtime)
        .poll()
        .await
        .unwrap()
    else {
        return false;
    };
    let message = scheduled.message;
    let processing_started = std::time::Instant::now();
    let terminal = Box::pin(runtime.process_message_with_plan_deferred(
        message.clone(),
        scheduled.dispatch_plan,
        &scheduled.scheduler_decision,
    ))
    .await
    .unwrap_or_else(|error| {
        let source_turn = message.source_refs.get("source_turn_id").map(|turn_id| {
            runtime
                .storage()
                .read_turn_by_id(turn_id)
                .map(|turn| turn.map(|turn| (turn.turn_id, turn.trigger, turn.terminal)))
        });
        let source_turn_message_ids =
            message.source_refs.get("source_turn_id").map(|turn_id| {
                runtime
                    .storage()
                    .read_messages_for_turn(turn_id, None)
                    .map(|messages| {
                        messages
                            .into_iter()
                            .take(8)
                            .map(|message| message.id)
                            .collect::<Vec<_>>()
                    })
            });
        let recent_turn_message_map = runtime.storage().read_recent_turns(8).map(|turns| {
            turns
                .into_iter()
                .map(|turn| {
                    (
                        turn.turn_id,
                        turn.trigger.and_then(|trigger| trigger.message_id),
                        turn.terminal.map(|terminal| terminal.kind),
                    )
                })
                .collect::<Vec<_>>()
        });
        panic!(
            "model input processing failed: {error:#}; message={}; source_refs={:?}; continuity_sources={:?}; source_turn_trigger_terminal={source_turn:?}; source_turn_message_ids={source_turn_message_ids:?}; recent_turn_message_map={recent_turn_message_map:?}",
            message.id,
            message.source_refs,
            crate::runtime::provider_recovery::continuity_sources(&message),
        );
    });
    runtime
        .finish_scheduled_message_processing(
            &message,
            scheduled.running_state.current_run_id.as_deref().unwrap(),
            processing_started,
            Ok(terminal),
        )
        .await
        .unwrap();
    true
}

#[test]
fn real_http_outage_has_one_send_per_route_and_then_parks_before_another_turn() {
    run_real_http_scenario(false, false, false);
}

#[test]
fn real_http_outage_with_untried_candidates_stops_at_three_requests_across_restart() {
    run_real_http_scenario(true, false, false);
}

#[test]
fn real_http_outage_recovers_one_due_probe_after_restart_and_keeps_other_incident() {
    run_real_http_scenario(false, true, false);
}

#[test]
fn real_http_outage_server_deadline_survives_restart_and_new_operator_input() {
    run_real_http_scenario(false, false, true);
}

fn run_real_http_scenario(extra_candidates: bool, restore: bool, server_deadline: bool) {
    let thread = std::thread::Builder::new()
        .name("provider-admission-http".into())
        .stack_size(8 * 1024 * 1024)
        .spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(real_http_outage_scenario(
                    extra_candidates,
                    restore,
                    server_deadline,
                ));
        })
        .unwrap();
    if let Err(panic) = thread.join() {
        std::panic::resume_unwind(panic);
    }
}

async fn real_http_outage_scenario(extra_candidates: bool, restore: bool, server_deadline: bool) {
    use std::sync::atomic::Ordering;

    let server = OutageServer::start(server_deadline).await;
    let home = tempfile::tempdir().unwrap();
    let mut config = config_with_urls(home.path(), [&server.url, &server.url]);
    if extra_candidates {
        for (provider, model) in [("gemini", "gemini-3-pro"), ("xai", "grok-4.7")] {
            let route = ModelRouteRef::parse(&format!("{provider}@default/{model}")).unwrap();
            let endpoint = config.providers.get_mut(&route.provider).unwrap();
            endpoint.base_url = server.url.clone();
            endpoint.credential = Some("admission-test-key".into());
            config.fallback_models.push(route);
        }
    }
    let clock = Arc::new(crate::runtime::clock::TestClock::new(Utc::now()));
    let runtime = open_runtime_with_clock(home.path(), config.clone(), clock.clone());
    runtime.enqueue(operator()).await.unwrap();
    assert!(process_next_model_input(&runtime).await);
    assert_eq!(server.calls.load(Ordering::SeqCst), 1);
    assert!(process_next_model_input(&runtime).await);
    assert_eq!(server.calls.load(Ordering::SeqCst), 2);
    let expected_requests = if extra_candidates {
        assert!(process_next_model_input(&runtime).await);
        3
    } else {
        2
    };
    assert!(!process_next_model_input(&runtime).await);
    let turn_index = runtime.agent_state().await.unwrap().turn_index;
    for _ in 0..4 {
        assert!(!process_next_model_input(&runtime).await);
    }
    assert_eq!(runtime.agent_state().await.unwrap().turn_index, turn_index);
    assert_eq!(server.calls.load(Ordering::SeqCst), expected_requests);
    let guard = runtime.inner.agent.lock().await;
    let parked = guard.queue.peek().unwrap();
    let parking = runtime
        .runtime_db()
        .provider_queue_parking("default", &parked.id)
        .unwrap()
        .unwrap();
    let episode = runtime
        .runtime_db()
        .provider_recovery_episode(&parking.episode_key)
        .unwrap()
        .unwrap();
    assert_eq!(episode.total_requests, expected_requests as i64);
    assert_eq!(
        parking.reason,
        if extra_candidates {
            "recovery_budget_exhausted"
        } else {
            "chain_cooling"
        }
    );
    drop(guard);
    drop(runtime);
    let reopened = open_runtime_with_clock(home.path(), config, clock.clone());
    for _ in 0..4 {
        assert!(!process_next_model_input(&reopened).await);
    }
    assert_eq!(server.calls.load(Ordering::SeqCst), expected_requests);
    assert_eq!(reopened.agent_state().await.unwrap().turn_index, turn_index);
    assert_eq!(
        reopened
            .runtime_db()
            .provider_queue_parking("default", &parking.message_id)
            .unwrap()
            .unwrap(),
        parking,
    );
    if server_deadline {
        assert!(parking.not_before >= clock.now() + Duration::minutes(59));
        let chain = reopened
            .provider_admission_chain(&reopened.agent_state().await.unwrap())
            .unwrap()
            .unwrap();
        let deadlines: Vec<_> = chain
            .candidates
            .iter()
            .map(|candidate| {
                reopened
                    .runtime_db()
                    .provider_admission_blocked(&candidate.scopes, clock.now())
                    .unwrap()
                    .unwrap()
                    .not_before
            })
            .collect();
        // Manual permission can skip local jitter, but never the server bound.
        let earliest_server_bound = reopened
            .runtime_db()
            .with_read(|connection| {
                let value: String = connection.query_row(
                    "SELECT MIN(server_not_before) FROM provider_transport_incidents
                 WHERE resolved_at IS NULL AND server_not_before IS NOT NULL",
                    [],
                    |row| row.get(0),
                )?;
                Ok(DateTime::parse_from_rfc3339(&value)?.with_timezone(&Utc))
            })
            .unwrap();
        let mut new_input = operator();
        new_input.priority = Priority::Interject;
        let message = reopened.enqueue(new_input).await.unwrap();
        for _ in 0..3 {
            assert!(!process_next_model_input(&reopened).await);
        }
        assert_eq!(server.calls.load(Ordering::SeqCst), expected_requests);
        assert_eq!(reopened.agent_state().await.unwrap().turn_index, turn_index);
        let operator_parking = reopened
            .runtime_db()
            .provider_queue_parking("default", &message.id)
            .unwrap()
            .unwrap();
        assert!(operator_parking.not_before >= earliest_server_bound);
        assert!(operator_parking.not_before >= clock.now() + Duration::minutes(59));
        for (candidate, deadline) in chain.candidates.iter().zip(deadlines) {
            assert_eq!(
                reopened
                    .runtime_db()
                    .provider_admission_blocked(&candidate.scopes, clock.now())
                    .unwrap()
                    .unwrap()
                    .not_before,
                deadline
            );
        }
    }
    if restore {
        clock.advance(
            (parking.not_before - clock.now()).to_std().unwrap()
                + std::time::Duration::from_secs(1),
        );
        server.healthy.store(true, Ordering::SeqCst);
        assert!(process_next_model_input(&reopened).await);
        assert_eq!(server.calls.load(Ordering::SeqCst), expected_requests + 1);
        let episode = reopened
            .runtime_db()
            .provider_recovery_episode(&parking.episode_key)
            .unwrap()
            .unwrap();
        assert_eq!(episode.state, ProviderRecoveryBudgetState::Resolved);
        assert!(reopened
            .runtime_db()
            .provider_queue_parking("default", &parking.message_id)
            .unwrap()
            .is_none());
        let unresolved = reopened
            .runtime_db()
            .with_read(|connection| {
                Ok(connection.query_row(
                    "SELECT COUNT(*) FROM provider_transport_incidents
                 WHERE resolved_at IS NULL AND consecutive_failures > 0",
                    [],
                    |row| row.get::<_, i64>(0),
                )?)
            })
            .unwrap();
        assert_eq!(
            unresolved, 1,
            "one route's success must not clear the other"
        );
    }
}
