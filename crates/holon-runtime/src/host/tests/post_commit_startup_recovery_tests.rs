use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc, Mutex as StdMutex,
};

use tracing::Subscriber;
use tracing_subscriber::{layer::Context as LayerContext, prelude::*, Layer};

use super::*;
use crate::{
    daemon::{read_quarantine_report, QuarantineReason, QuarantineStage},
    runtime::state_mutation::committed_publication::{
        CommittedPublicationDomainTag, CommittedPublicationRequiresPreparation,
        CommittedPublicationUnsafeReason, PostCommitFaultHooks, PostCommitInjectedDomainFault,
        PostCommitInjectedRebuildFault,
    },
    startup::StartupObservation,
};

#[derive(Clone, Default)]
struct CapturedLogs {
    lines: Arc<StdMutex<Vec<String>>>,
}

impl CapturedLogs {
    fn snapshot(&self) -> Vec<String> {
        self.lines.lock().unwrap().clone()
    }

    fn joined(&self) -> String {
        self.snapshot().join("\n")
    }
}

struct LogCaptureLayer(CapturedLogs);

#[derive(Default)]
struct FieldVisitor {
    parts: Vec<String>,
}

impl tracing::field::Visit for FieldVisitor {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        self.parts.push(format!("{}={value:?}", field.name()));
    }

    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        self.parts.push(format!("{}={value}", field.name()));
    }

    fn record_u64(&mut self, field: &tracing::field::Field, value: u64) {
        self.parts.push(format!("{}={value}", field.name()));
    }

    fn record_i64(&mut self, field: &tracing::field::Field, value: i64) {
        self.parts.push(format!("{}={value}", field.name()));
    }

    fn record_bool(&mut self, field: &tracing::field::Field, value: bool) {
        self.parts.push(format!("{}={value}", field.name()));
    }
}

impl<S: Subscriber> Layer<S> for LogCaptureLayer {
    fn on_event(&self, event: &tracing::Event<'_>, _ctx: LayerContext<'_, S>) {
        let mut visitor = FieldVisitor::default();
        event.record(&mut visitor);
        self.0.lines.lock().unwrap().push(format!(
            "{}: {}",
            event.metadata().level(),
            visitor.parts.join(" ")
        ));
    }
}

async fn run_with_captured_logs<Fut>(fut: Fut) -> (Fut::Output, CapturedLogs)
where
    Fut: std::future::Future,
{
    use tracing::instrument::WithSubscriber;
    let logs = CapturedLogs::default();
    let subscriber = tracing_subscriber::registry().with(LogCaptureLayer(logs.clone()));
    let output = fut.with_subscriber(subscriber).await;
    (output, logs)
}

async fn seed_post_commit_owner_with_tasks(host: &RuntimeHost, agent_id: &str, task_ids: &[&str]) {
    host.create_named_agent(agent_id, None).await.unwrap();
    let runtime = match host.try_get_loaded_runtime(agent_id).await {
        Some(runtime) => runtime,
        None => host
            .activate_agent(agent_id, RuntimeActivationReason::AgentLifecycle)
            .await
            .unwrap(),
    };
    crate::runtime::tests::support::persist_timer_creation_for_restart(
        &runtime,
        &startup_timer_fixture(
            &format!("timer-{agent_id}"),
            agent_id,
            TimerStatus::Active,
            None,
            Some(Utc::now() + chrono::Duration::hours(1)),
        ),
    )
    .await
    .unwrap();
    let now = Utc::now();
    for task_id in task_ids {
        crate::runtime::tests::support::persist_task_transition(
            &runtime,
            &TaskRecord {
                id: (*task_id).to_owned(),
                agent_id: agent_id.to_owned(),
                kind: TaskKind::CommandTask,
                status: TaskStatus::Running,
                created_at: now,
                updated_at: now,
                parent_message_id: None,
                work_item_id: None,
                summary: None,
                detail: None,
                recovery: None,
            },
            "startup_post_commit_running_task_fixture",
        )
        .await
        .unwrap();
    }
    drop(runtime);
    host.unload_runtime(agent_id).await;
}

async fn seed_post_commit_owner_with_message(host: &RuntimeHost, agent_id: &str) {
    let task_id = format!("task-{agent_id}");
    seed_post_commit_owner_with_tasks(host, agent_id, &[task_id.as_str()]).await;
}

#[tokio::test]
async fn single_fault_post_commit_rebuilds_once_and_matches_fault_free_control() {
    // 1. Fault-free control run with two agents in one process.
    let (_control_home, control_host) = canonical_test_host();
    for id in ["a-rebuild", "b-healthy"] {
        seed_post_commit_owner_with_message(&control_host, id).await;
    }
    let control_host = restart_fixture_host(control_host).await;
    let control_obs = StartupObservation::with_id("startup_control_5593".into());
    control_host
        .recover_startup_observed(&control_obs)
        .await
        .unwrap();
    let control_task = control_host
        .agent_storage("a-rebuild")
        .unwrap()
        .latest_task_record("task-a-rebuild")
        .unwrap()
        .expect("control task exists");
    let control_timers = control_host
        .runtime_db()
        .timers()
        .recent_for_agent("a-rebuild", 100)
        .unwrap();
    let control_events_count = control_host
        .agent_storage("a-rebuild")
        .unwrap()
        .read_recent_events(200)
        .unwrap()
        .iter()
        .filter(|event| event.kind == "task_interrupted_on_restart")
        .count();
    let control_followup = control_host
        .try_get_loaded_runtime("a-rebuild")
        .await
        .unwrap()
        .enqueue(MessageEnvelope::new(
            "a-rebuild",
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: None,
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: "post-startup-check".into(),
            },
        ))
        .await
        .unwrap();
    assert!(!control_followup.id.is_empty());
    control_host.shutdown().await.unwrap();

    // 2. Single-fault run: real SQL commit succeeds on `a-rebuild`, then first
    // post-commit derived-domain install fails locally once; in-place rebuild
    // runs once and succeeds without replaying SQL or restarting the daemon.
    let (_home, host) = canonical_test_host();
    for id in ["a-rebuild", "b-healthy"] {
        seed_post_commit_owner_with_message(&host, id).await;
    }
    let host = restart_fixture_host(host).await;
    let install_faults = Arc::new(AtomicUsize::new(0));
    let rebuild_calls = Arc::new(AtomicUsize::new(0));
    let install_faults_hook = install_faults.clone();
    let rebuild_calls_hook = rebuild_calls.clone();
    host.set_post_commit_fault_hooks_for_test(
        "a-rebuild",
        Some(PostCommitFaultHooks {
            on_install: Some(Arc::new(move |_scope, _op_id| {
                if install_faults_hook.fetch_add(1, Ordering::SeqCst) == 0 {
                    vec![
                        PostCommitInjectedDomainFault::LocalDomain {
                            domain: CommittedPublicationDomainTag::Work,
                            raw_error_message: "Bearer SECRET_SINGLE_FAULT_5593 raw_work_payload"
                                .into(),
                        },
                        PostCommitInjectedDomainFault::LocalDomain {
                            domain: CommittedPublicationDomainTag::InputEvidence,
                            raw_error_message: "api_key=SECRET_SINGLE_FAULT_5593".into(),
                        },
                    ]
                } else {
                    Vec::new()
                }
            })),
            on_rebuild: Some(Arc::new(move |_scope, _op_id, attempt| {
                assert_eq!(attempt, 1, "at-most-once rebuild per commit group");
                rebuild_calls_hook.fetch_add(1, Ordering::SeqCst);
                PostCommitInjectedRebuildFault::AllowRebuild
            })),
        }),
    );

    let obs = StartupObservation::with_id("startup_single_fault_5593".into());
    host.begin_quarantine_report(&obs).await;
    let (result, logs) = run_with_captured_logs(host.recover_startup_observed(&obs)).await;
    result.expect("single post-commit fault must recover in place during startup");

    assert_eq!(install_faults.load(Ordering::SeqCst), 1);
    assert_eq!(rebuild_calls.load(Ordering::SeqCst), 1);
    assert_eq!(host.quarantined_agent_count().await, 0);
    for id in ["a-rebuild", "b-healthy"] {
        assert!(
            host.try_get_loaded_runtime(id).await.is_some(),
            "{id} must complete startup in the same process"
        );
    }

    // Durable task, timer, notifications, and subsequent consumption match control.
    let rebuilt_task = host
        .agent_storage("a-rebuild")
        .unwrap()
        .latest_task_record("task-a-rebuild")
        .unwrap()
        .expect("rebuilt task exists");
    assert_eq!(rebuilt_task.status, control_task.status);
    assert_eq!(rebuilt_task.status, TaskStatus::Interrupted);
    let rebuilt_timers = host
        .runtime_db()
        .timers()
        .recent_for_agent("a-rebuild", 100)
        .unwrap();
    assert_eq!(rebuilt_timers.len(), control_timers.len());
    assert_eq!(rebuilt_timers[0].status, control_timers[0].status);
    let rebuilt_events_count = host
        .agent_storage("a-rebuild")
        .unwrap()
        .read_recent_events(200)
        .unwrap()
        .iter()
        .filter(|event| event.kind == "task_interrupted_on_restart")
        .count();
    assert_eq!(
        rebuilt_events_count, control_events_count,
        "in-place rebuild must not duplicate durable task interruption events"
    );

    // Subsequent message submission works cleanly on both agents.
    for id in ["a-rebuild", "b-healthy"] {
        let rt = host.try_get_loaded_runtime(id).await.unwrap();
        let enqueued = rt
            .enqueue(MessageEnvelope::new(
                id,
                MessageKind::OperatorPrompt,
                MessageOrigin::Operator {
                    actor_id: None,
                    actor_display_name: None,
                },
                AuthorityClass::OperatorInstruction,
                Priority::Normal,
                MessageBody::Text {
                    text: format!("post-rebuild-ok-{id}"),
                },
            ))
            .await
            .unwrap();
        assert!(!enqueued.id.is_empty());
    }

    // Verify sanitized structured logs identify rebuild branch and redact secrets.
    let log_text = logs.joined();
    assert!(
        log_text.contains("disposition=rebuilt_in_place")
            && log_text.contains("rebuild_attempts=1")
            && log_text.contains("rebuild_outcome=succeeded")
            && log_text.contains("commit_certainty=confirmed_committed"),
        "missing expected rebuild telemetry in logs:\n{log_text}"
    );
    assert!(
        !log_text.contains("SECRET_SINGLE_FAULT_5593") && !log_text.contains("raw_work_payload"),
        "sensitive marker leaked into logs:\n{log_text}"
    );

    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn persistent_local_post_commit_fault_quarantines_first_candidate_fences_and_recovers() {
    let (_home, host) = canonical_test_host();
    // `a-persistent` sorts alphabetically before `b-healthy`, so it enters first.
    // Seed two running tasks on `a-persistent` so Attempt 1 commits task-1
    // and quarantines, Attempt 2 (explicit retry while fault is still active)
    // does NOT replay task-1 and commits task-2 before failing again, and
    // Attempt 3 (after clearing fault) completes cleanly with both tasks
    // interrupted exactly once!
    seed_post_commit_owner_with_tasks(
        &host,
        "a-persistent",
        &["task-a-persistent", "task-a-persistent-2"],
    )
    .await;
    seed_observed_startup_owner(&host, "b-healthy").await;
    let incarnation = host
        .active_agent_identity("a-persistent")
        .unwrap()
        .incarnation;
    let host = restart_fixture_host(host).await;

    let rebuild_calls = Arc::new(AtomicUsize::new(0));
    let rebuild_calls_hook = rebuild_calls.clone();
    host.set_post_commit_fault_hooks_for_test(
        "a-persistent",
        Some(PostCommitFaultHooks {
            on_install: Some(Arc::new(|_scope, _op_id| {
                vec![
                    PostCommitInjectedDomainFault::LocalDomain {
                        domain: CommittedPublicationDomainTag::Task,
                        raw_error_message: "RAW_PAYLOAD_PERSISTENT_5593 secret_token=TOP_SECRET_1"
                            .into(),
                    },
                    PostCommitInjectedDomainFault::LocalDomain {
                        domain: CommittedPublicationDomainTag::Scheduling,
                        raw_error_message: "Bearer PERSISTENT_SECRET_5593".into(),
                    },
                ]
            })),
            on_rebuild: Some(Arc::new(move |_scope, _op_id, attempt| {
                assert_eq!(attempt, 1);
                rebuild_calls_hook.fetch_add(1, Ordering::SeqCst);
                PostCommitInjectedRebuildFault::LocalRebuildFailure {
                    raw_error_message: "api_key=PERSISTENT_SECRET_5593 local rebuild failed".into(),
                }
            })),
        }),
    );

    let obs = StartupObservation::with_id("startup_persistent_local_5593".into());
    host.begin_quarantine_report(&obs).await;
    let (result, logs) = run_with_captured_logs(host.recover_startup_observed(&obs)).await;
    result.expect("persistent single-agent post-commit fault must isolate only that agent");

    assert_eq!(rebuild_calls.load(Ordering::SeqCst), 1);

    // Healthy peer started and processes work cleanly.
    let healthy = host
        .try_get_loaded_runtime("b-healthy")
        .await
        .expect("healthy candidate after faulty candidate must still start");
    let healthy_msg = healthy
        .enqueue(MessageEnvelope::new(
            "b-healthy",
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: None,
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: "healthy-peer-serving".into(),
            },
        ))
        .await
        .unwrap();
    assert!(!healthy_msg.id.is_empty());

    // Faulty candidate is NOT published as a half-initialized instance and is quarantined.
    assert!(host.try_get_loaded_runtime("a-persistent").await.is_none());
    assert!(host.agent_is_quarantined("a-persistent", incarnation).await);
    assert_eq!(host.quarantined_agent_count().await, 1);
    let (activity_agents, omitted) = host.quarantined_agent_activity().await;
    assert_eq!(omitted, 0);
    assert_eq!(activity_agents.len(), 1);
    assert_eq!(activity_agents[0].agent_id, "a-persistent");
    assert_eq!(
        activity_agents[0].stage,
        holon_client::wire::RuntimeActivityQuarantineStage::StartupRecovery
    );
    assert_eq!(
        activity_agents[0].reason,
        holon_client::wire::RuntimeActivityQuarantineReason::CommittedPublicationRequiresPreparation
    );

    let report = || serde_json::to_value(read_quarantine_report(host.config().as_ref())).unwrap();
    assert_eq!(
        report()["summary"]["current"]["entries"][0]["stage"],
        "startup_recovery"
    );
    assert_eq!(
        report()["summary"]["current"]["entries"][0]["reason"],
        "committed_publication_requires_preparation"
    );

    // Owner fencing proof: no published root remains on the slot and the owner epoch advanced.
    let current_owner = host
        .inner
        .mutation_owners
        .current_owner("a-persistent", incarnation)
        .unwrap();
    assert!(
        current_owner.owner_epoch() >= 2,
        "old owner epoch must be fenced"
    );
    assert!(
        current_owner.capture().unwrap().is_none(),
        "fenced quarantined agent must not leave a published root"
    );

    // Committed SQL effect (interrupted task + its single terminal result message) survived intact.
    let durable_task_before_retry = host
        .agent_storage("a-persistent")
        .unwrap()
        .latest_task_record("task-a-persistent")
        .unwrap()
        .expect("committed task record preserved");
    assert_eq!(durable_task_before_retry.status, TaskStatus::Interrupted);
    let queue_before_bypass = host
        .agent_storage("a-persistent")
        .unwrap()
        .latest_queue_entries()
        .unwrap();
    let interrupted_events_before = host
        .agent_storage("a-persistent")
        .unwrap()
        .read_recent_events(200)
        .unwrap()
        .iter()
        .filter(|event| event.kind == "task_interrupted_on_restart")
        .count();
    assert_eq!(interrupted_events_before, 1);

    // Ordinary activation bypasses must all be blocked with AgentQuarantined; no generation churn.
    let generation_before = host.inner.runtimes.read().await.next_generation;
    for reason in [
        RuntimeActivationReason::OperatorControl,
        RuntimeActivationReason::ExternalIngress,
        RuntimeActivationReason::StartupRecovery,
        RuntimeActivationReason::SchedulerDispatch,
        RuntimeActivationReason::Wake,
        RuntimeActivationReason::AgentLifecycle,
        RuntimeActivationReason::ChildSupervision,
    ] {
        let err = host
            .activate_agent("a-persistent", reason)
            .await
            .err()
            .expect("ordinary activation must not bypass post-commit quarantine");
        let quarantined = err
            .downcast_ref::<AgentQuarantined>()
            .expect("ordinary activation must return AgentQuarantined");
        assert_eq!(
            quarantined.reason,
            QuarantineReason::CommittedPublicationRequiresPreparation
        );
        assert_eq!(quarantined.stage, QuarantineStage::StartupRecovery);
    }
    assert_eq!(
        host.inner.runtimes.read().await.next_generation,
        generation_before,
        "ordinary activations must not spawn or hot-loop"
    );
    assert_eq!(
        host.agent_storage("a-persistent")
            .unwrap()
            .latest_queue_entries()
            .unwrap(),
        queue_before_bypass
    );

    // Wrong-incarnation explicit retry must be rejected before activation.
    let wrong_inc_err = host
        .retry_quarantine_for_incarnation("a-persistent", Some(incarnation + 7))
        .await
        .err()
        .expect("wrong incarnation retry must fail");
    assert!(
        wrong_inc_err.to_string().contains("incarnation"),
        "expected incarnation mismatch error, got: {wrong_inc_err:#}"
    );
    assert!(host.agent_is_quarantined("a-persistent", incarnation).await);
    assert!(host.try_get_loaded_runtime("a-persistent").await.is_none());

    // Repeated explicit retry while persistent fault is STILL active stays quarantined & fenced.
    // Attempt 1 already committed `task-a-persistent`; Attempt 2 does not replay it and
    // commits `task-a-persistent-2`, hitting the persistent post-commit fault again.
    let repeated_retry_err = host
        .retry_quarantine_for_incarnation("a-persistent", Some(incarnation))
        .await
        .err()
        .expect("retry while persistent fault active must remain quarantined");
    assert!(
        format!("{repeated_retry_err:?}").contains("Quarantined")
            || repeated_retry_err.to_string().contains("quarantined"),
        "expected quarantine error on repeated failure, got: {repeated_retry_err:#}"
    );
    assert!(host.agent_is_quarantined("a-persistent", incarnation).await);
    assert!(host.try_get_loaded_runtime("a-persistent").await.is_none());

    // Clear the persistent fault, then run explicit same-incarnation retry -> recovers cleanly!
    host.set_post_commit_fault_hooks_for_test("a-persistent", None);
    let recovered_inc = host
        .retry_quarantine_for_incarnation("a-persistent", Some(incarnation))
        .await
        .expect("explicit same-incarnation retry must recover after fault is cleared");
    assert_eq!(recovered_inc, incarnation);
    assert!(!host.agent_is_quarantined("a-persistent", incarnation).await);
    assert_eq!(host.quarantined_agent_count().await, 0);
    assert_eq!(
        report()["summary"]["current"]["entries"],
        serde_json::json!([])
    );
    let recovered_rt = host
        .try_get_loaded_runtime("a-persistent")
        .await
        .expect("recovered agent must now be loaded");

    // Verify committed effects were neither lost nor duplicated across quarantine + retries:
    // both tasks interrupted exactly once (2 total events, 1 per task).
    let task2_after = host
        .agent_storage("a-persistent")
        .unwrap()
        .latest_task_record("task-a-persistent-2")
        .unwrap()
        .expect("second task record preserved");
    assert_eq!(task2_after.status, TaskStatus::Interrupted);
    let interrupted_events_after = host
        .agent_storage("a-persistent")
        .unwrap()
        .read_recent_events(200)
        .unwrap()
        .iter()
        .filter(|event| event.kind == "task_interrupted_on_restart")
        .count();
    assert_eq!(
        interrupted_events_after, 2,
        "each committed task interruption must occur exactly once across quarantine and recovery"
    );
    let followup = recovered_rt
        .enqueue(MessageEnvelope::new(
            "a-persistent",
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: None,
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: "recovered-and-serving".into(),
            },
        ))
        .await
        .unwrap();
    assert!(!followup.id.is_empty());

    // Verify logs distinguish quarantine branch and never leak injected sensitive markers.
    let log_text = logs.joined();
    assert!(
        log_text.contains("quarantine_reason=committed_publication_requires_preparation")
            && log_text.contains("rebuild_outcome=failed")
            && log_text.contains("commit_certainty=confirmed_committed"),
        "missing expected quarantine telemetry in logs:\n{log_text}"
    );
    assert!(
        !log_text.contains("RAW_PAYLOAD_PERSISTENT_5593")
            && !log_text.contains("PERSISTENT_SECRET_5593")
            && !log_text.contains("TOP_SECRET_1"),
        "sensitive marker leaked into logs:\n{log_text}"
    );

    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn persistent_post_commit_fault_on_default_agent_warns_and_healthy_peer_serves() {
    let (_home, host) = canonical_test_host();
    let default_id = host.config().default_agent_id.clone();
    seed_observed_startup_owner(&host, &default_id).await;
    seed_observed_startup_owner(&host, "peer-healthy").await;
    let default_inc = host.active_agent_identity(&default_id).unwrap().incarnation;
    let host = restart_fixture_host(host).await;

    host.set_post_commit_fault_hooks_for_test(
        &default_id,
        Some(PostCommitFaultHooks {
            on_install: Some(Arc::new(|_scope, _op_id| {
                vec![PostCommitInjectedDomainFault::LocalDomain {
                    domain: CommittedPublicationDomainTag::Work,
                    raw_error_message: "default-agent-local-fault".into(),
                }]
            })),
            on_rebuild: Some(Arc::new(|_scope, _op_id, _attempt| {
                PostCommitInjectedRebuildFault::LocalRebuildFailure {
                    raw_error_message: "default-agent-rebuild-failed".into(),
                }
            })),
        }),
    );

    let obs = StartupObservation::with_id("startup_default_post_commit_5593".into());
    host.begin_quarantine_report(&obs).await;
    let ((), logs) = run_with_captured_logs(async {
        host.recover_startup_observed(&obs).await.unwrap();
        host.prepare_default_runtime_for_serve_observed(&obs)
            .await
            .unwrap();
    })
    .await;

    assert!(host.agent_is_quarantined(&default_id, default_inc).await);
    assert!(host.try_get_loaded_runtime(&default_id).await.is_none());
    assert!(host.try_get_loaded_runtime("peer-healthy").await.is_some());
    // Zero-quarantine upgrade gate remains nonzero.
    assert_eq!(host.quarantined_agent_count().await, 1);

    let log_text = logs.joined();
    assert!(
        log_text.contains("NoActiveDefaultAgent"),
        "default agent post-commit quarantine must emit NoActiveDefaultAgent warning:\n{log_text}"
    );
    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn cold_restart_reevaluates_from_authoritative_facts_not_old_quarantine_report() {
    let (_home, host) = canonical_test_host();
    seed_observed_startup_owner(&host, "a-cold-restart").await;
    let incarnation = host
        .active_agent_identity("a-cold-restart")
        .unwrap()
        .incarnation;
    let host = restart_fixture_host(host).await;

    // Boot 1: persistent local fault isolates `a-cold-restart` and writes quarantine-summary.json.
    host.set_post_commit_fault_hooks_for_test(
        "a-cold-restart",
        Some(PostCommitFaultHooks {
            on_install: Some(Arc::new(|_scope, _op_id| {
                vec![PostCommitInjectedDomainFault::LocalDomain {
                    domain: CommittedPublicationDomainTag::Work,
                    raw_error_message: "boot1-fault".into(),
                }]
            })),
            on_rebuild: Some(Arc::new(|_scope, _op_id, _attempt| {
                PostCommitInjectedRebuildFault::LocalRebuildFailure {
                    raw_error_message: "boot1-rebuild-failed".into(),
                }
            })),
        }),
    );
    let obs1 = StartupObservation::with_id("startup_cold_boot1_5593".into());
    host.begin_quarantine_report(&obs1).await;
    host.recover_startup_observed(&obs1).await.unwrap();
    assert!(
        host.agent_is_quarantined("a-cold-restart", incarnation)
            .await
    );
    let persisted = serde_json::to_value(read_quarantine_report(host.config().as_ref())).unwrap();
    assert_eq!(
        persisted["summary"]["current"]["entries"][0]["agent_id"],
        "a-cold-restart"
    );

    // Boot 2 (cold restart with fault cleared, old quarantine-summary.json still on disk):
    // must NOT inherit old quarantine from disk; evaluates authoritative facts and succeeds.
    let host2 = restart_fixture_host(host).await;
    let obs2 = StartupObservation::with_id("startup_cold_boot2_5593".into());
    host2.begin_quarantine_report(&obs2).await;
    host2.recover_startup_observed(&obs2).await.unwrap();
    assert!(
        !host2
            .agent_is_quarantined("a-cold-restart", incarnation)
            .await
    );
    assert_eq!(host2.quarantined_agent_count().await, 0);
    // Activate cleanly on Boot 2 and verify committed task interruption was not duplicated.
    let rt2 = host2
        .activate_agent("a-cold-restart", RuntimeActivationReason::OperatorControl)
        .await
        .unwrap();
    rt2.wait_for_bootstrap().await.unwrap();
    let interrupted_count = host2
        .agent_storage("a-cold-restart")
        .unwrap()
        .read_recent_events(200)
        .unwrap()
        .iter()
        .filter(|event| event.kind == "task_interrupted_on_restart")
        .count();
    assert_eq!(interrupted_count, 1);

    // Boot 3 (cold restart where fault is STILL active on a new startup task):
    // re-evaluates authoritative facts and re-quarantines cleanly.
    let now = Utc::now();
    crate::runtime::tests::support::persist_task_transition(
        &rt2,
        &TaskRecord {
            id: "task-a-cold-restart-boot3".into(),
            agent_id: "a-cold-restart".into(),
            kind: TaskKind::CommandTask,
            status: TaskStatus::Running,
            created_at: now,
            updated_at: now,
            parent_message_id: None,
            work_item_id: None,
            summary: None,
            detail: None,
            recovery: None,
        },
        "boot3_running_task",
    )
    .await
    .unwrap();
    drop(rt2);
    let host3 = restart_fixture_host(host2).await;
    host3.set_post_commit_fault_hooks_for_test(
        "a-cold-restart",
        Some(PostCommitFaultHooks {
            on_install: Some(Arc::new(|_scope, _op_id| {
                vec![PostCommitInjectedDomainFault::LocalDomain {
                    domain: CommittedPublicationDomainTag::Task,
                    raw_error_message: "boot3-fault".into(),
                }]
            })),
            on_rebuild: Some(Arc::new(|_scope, _op_id, _attempt| {
                PostCommitInjectedRebuildFault::LocalRebuildFailure {
                    raw_error_message: "boot3-rebuild-failed".into(),
                }
            })),
        }),
    );
    let obs3 = StartupObservation::with_id("startup_cold_boot3_5593".into());
    host3.begin_quarantine_report(&obs3).await;
    host3.recover_startup_observed(&obs3).await.unwrap();
    assert!(
        host3
            .agent_is_quarantined("a-cold-restart", incarnation)
            .await
    );
    assert!(host3
        .try_get_loaded_runtime("a-cold-restart")
        .await
        .is_none());
    host3.shutdown().await.unwrap();
}

#[tokio::test]
async fn counterexamples_unsafe_unknown_cross_scope_shared_and_fencing_failures_stay_hard_error() {
    struct Case {
        name: &'static str,
        hooks: PostCommitFaultHooks,
        fencing_fault: Option<&'static str>,
        expected_reason: CommittedPublicationUnsafeReason,
        expected_rebuild_attempts: u8,
    }

    let cases = vec![
        Case {
            name: "mixed_safe_and_unsafe_domains",
            hooks: PostCommitFaultHooks {
                on_install: Some(Arc::new(|_scope, _op_id| {
                    vec![
                        PostCommitInjectedDomainFault::LocalDomain {
                            domain: CommittedPublicationDomainTag::Work,
                            raw_error_message: "safe-work-SECRET_HARD_FAIL_5593".into(),
                        },
                        PostCommitInjectedDomainFault::CrossScopeAck {
                            domain: CommittedPublicationDomainTag::InputEvidence,
                            raw_error_message: "foreign-input-SECRET_HARD_FAIL_5593".into(),
                        },
                    ]
                })),
                on_rebuild: None,
            },
            fencing_fault: None,
            expected_reason: CommittedPublicationUnsafeReason::CrossScopeAck,
            expected_rebuild_attempts: 0,
        },
        Case {
            name: "unknown_commit_outcome",
            hooks: PostCommitFaultHooks {
                on_install: Some(Arc::new(|_scope, _op_id| {
                    vec![PostCommitInjectedDomainFault::UnknownCommitOutcome {
                        raw_error_message: "unknown-commit-SECRET_HARD_FAIL_5593".into(),
                    }]
                })),
                on_rebuild: None,
            },
            fencing_fault: None,
            expected_reason: CommittedPublicationUnsafeReason::UnknownCommitOutcome,
            expected_rebuild_attempts: 0,
        },
        Case {
            name: "cross_scope_scheduler_events_ack",
            hooks: PostCommitFaultHooks {
                on_install: Some(Arc::new(|_scope, _op_id| {
                    vec![PostCommitInjectedDomainFault::CrossScopeAck {
                        domain: CommittedPublicationDomainTag::SchedulerEvents,
                        raw_error_message: "cross-scope-SECRET_HARD_FAIL_5593".into(),
                    }]
                })),
                on_rebuild: None,
            },
            fencing_fault: None,
            expected_reason: CommittedPublicationUnsafeReason::CrossScopeAck,
            expected_rebuild_attempts: 0,
        },
        Case {
            name: "shared_storage_failure_during_rebuild",
            hooks: PostCommitFaultHooks {
                on_install: Some(Arc::new(|_scope, _op_id| {
                    vec![PostCommitInjectedDomainFault::LocalDomain {
                        domain: CommittedPublicationDomainTag::Work,
                        raw_error_message: "local-work-SECRET_HARD_FAIL_5593".into(),
                    }]
                })),
                on_rebuild: Some(Arc::new(|_scope, _op_id, _attempt| {
                    PostCommitInjectedRebuildFault::SharedStorageFailure {
                        raw_error_message: "sqlite-ioerr-SECRET_HARD_FAIL_5593".into(),
                    }
                })),
            },
            fencing_fault: None,
            expected_reason: CommittedPublicationUnsafeReason::SharedStorageOrSystemError,
            expected_rebuild_attempts: 1,
        },
        Case {
            name: "fencing_failure_prevents_quarantine",
            hooks: PostCommitFaultHooks {
                on_install: Some(Arc::new(|_scope, _op_id| {
                    vec![PostCommitInjectedDomainFault::LocalDomain {
                        domain: CommittedPublicationDomainTag::Task,
                        raw_error_message: "local-task-SECRET_HARD_FAIL_5593".into(),
                    }]
                })),
                on_rebuild: Some(Arc::new(|_scope, _op_id, _attempt| {
                    PostCommitInjectedRebuildFault::LocalRebuildFailure {
                        raw_error_message: "local-rebuild-SECRET_HARD_FAIL_5593".into(),
                    }
                })),
            },
            fencing_fault: Some("fence-failed-SECRET_HARD_FAIL_5593"),
            expected_reason: CommittedPublicationUnsafeReason::FencingFailed,
            expected_rebuild_attempts: 1,
        },
    ];

    for case in cases {
        let (_home, host) = canonical_test_host();
        for id in ["a-hard-fail", "z-peer"] {
            seed_observed_startup_owner(&host, id).await;
        }
        let incarnation = host
            .active_agent_identity("a-hard-fail")
            .unwrap()
            .incarnation;
        let host = restart_fixture_host(host).await;
        host.set_post_commit_fault_hooks_for_test("a-hard-fail", Some(case.hooks));
        if let Some(fault) = case.fencing_fault {
            host.set_post_commit_quarantine_fencing_fault_for_test(
                "a-hard-fail",
                Some(fault.to_owned()),
            );
        }

        let obs = StartupObservation::with_id(format!("startup_counterexample_{}", case.name));
        host.begin_quarantine_report(&obs).await;
        let (result, logs) = run_with_captured_logs(host.recover_startup_observed(&obs)).await;
        let error = result.expect_err(&format!(
            "case `{}` must propagate a hard failure, not quarantine",
            case.name
        ));
        assert!(
            error.downcast_ref::<AgentQuarantined>().is_none(),
            "case `{}` must not convert to AgentQuarantined",
            case.name
        );
        let typed = error
            .chain()
            .find_map(|source| source.downcast_ref::<CommittedPublicationRequiresPreparation>())
            .unwrap_or_else(|| {
                panic!(
                    "case `{}` missing typed CommittedPublicationRequiresPreparation: {error:#}",
                    case.name
                )
            });
        assert_eq!(
            typed.unsafe_reason,
            Some(case.expected_reason),
            "case `{}` wrong unsafe_reason",
            case.name
        );
        assert_eq!(
            typed.rebuild_attempts, case.expected_rebuild_attempts,
            "case `{}` wrong rebuild_attempts",
            case.name
        );
        assert!(
            !host.agent_is_quarantined("a-hard-fail", incarnation).await,
            "case `{}` must NOT leave agent quarantined",
            case.name
        );
        assert_eq!(
            host.quarantined_agent_count().await,
            0,
            "case `{}` must leave quarantined count at 0",
            case.name
        );

        let log_text = logs.joined();
        assert!(
            log_text.contains("disposition=hard_failure")
                && log_text.contains(&format!(
                    "hard_error_reason={}",
                    case.expected_reason.as_str()
                )),
            "case `{}` logs missing hard-failure discrimination:\n{log_text}",
            case.name
        );
        assert!(
            !log_text.contains("SECRET_HARD_FAIL_5593"),
            "case `{}` leaked sensitive marker in logs:\n{log_text}",
            case.name
        );
        host.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn non_regression_pre_commit_isolation_stays_separate_from_post_commit_quarantine() {
    let (_home, host) = canonical_test_host();
    for id in ["a-precommit", "b-healthy"] {
        seed_observed_startup_owner(&host, id).await;
    }
    let incarnation = host
        .active_agent_identity("a-precommit")
        .unwrap()
        .incarnation;
    let host = restart_fixture_host(host).await;
    let obs = StartupObservation::with_id("startup_precommit_non_regression_5593".into())
        .with_test_hook(Arc::new(move |observation, phase| {
            Box::pin(async move {
                if phase == "runtime.bootstrap.tasks"
                    && observation.agent_id.as_deref() == Some("a-precommit")
                {
                    return Err(crate::runtime::AgentLocalMissingStart {
                        agent_id: "a-precommit".into(),
                        incarnation,
                    }
                    .into());
                }
                Ok(())
            })
        }));
    host.begin_quarantine_report(&obs).await;
    host.recover_startup_observed(&obs).await.unwrap();

    assert!(host.try_get_loaded_runtime("b-healthy").await.is_some());
    assert!(host.agent_is_quarantined("a-precommit", incarnation).await);
    let (agents, _) = host.quarantined_agent_activity().await;
    assert_eq!(agents.len(), 1);
    assert_eq!(
        agents[0].reason,
        holon_client::wire::RuntimeActivityQuarantineReason::DispatchMemoryMissingStart
    );
    // Pre-commit isolation must stay distinct from post-commit explicit-retry quarantine.
    let retry_err = host
        .retry_constructor_quarantine("a-precommit")
        .await
        .err()
        .expect("pre-commit dispatch_memory_missing_start is not an explicit-retry quarantine");
    assert!(
        retry_err
            .to_string()
            .contains("no quarantine requiring an explicit retry"),
        "unexpected error: {retry_err:#}"
    );
    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn current_read_writes_in_place_rebuild_preserves_live_event_stream_qualification() {
    let (_home, host) = canonical_test_host();
    seed_post_commit_owner_with_message(&host, "a-current-rebuild").await;
    let host = restart_fixture_host(host).await;

    let page = host
        .operator_event_page(
            "a-current-rebuild",
            None,
            None,
            16,
            crate::storage::EventLogPageOrder::Desc,
            |_| Ok(|_: &crate::types::AuditEvent| true),
        )
        .await
        .unwrap();
    let stream_scope = host.event_stream_scope(&page).unwrap();
    drop(page);
    let mut rx = host.subscribe_events();

    let install_faults = Arc::new(AtomicUsize::new(0));
    let rebuild_calls = Arc::new(AtomicUsize::new(0));
    let install_hook = install_faults.clone();
    let rebuild_hook = rebuild_calls.clone();
    host.set_post_commit_fault_hooks_for_test(
        "a-current-rebuild",
        Some(PostCommitFaultHooks {
            on_install: Some(Arc::new(move |_scope, _op_id| {
                if install_hook.fetch_add(1, Ordering::SeqCst) == 0 {
                    vec![PostCommitInjectedDomainFault::LocalDomain {
                        domain: CommittedPublicationDomainTag::CurrentReadWrites,
                        raw_error_message: "Bearer CURRENT_SECRET_5593 baseline mismatch".into(),
                    }]
                } else {
                    Vec::new()
                }
            })),
            on_rebuild: Some(Arc::new(move |_scope, _op_id, attempt| {
                assert_eq!(attempt, 1);
                rebuild_hook.fetch_add(1, Ordering::SeqCst);
                PostCommitInjectedRebuildFault::AllowRebuild
            })),
        }),
    );

    let obs = StartupObservation::with_id("startup_current_rebuild_live_frame_5593".into());
    host.recover_startup_observed(&obs)
        .await
        .expect("CurrentReadWrites in-place rebuild must succeed");
    assert_eq!(install_faults.load(Ordering::SeqCst), 1);
    assert_eq!(rebuild_calls.load(Ordering::SeqCst), 1);
    assert!(host
        .try_get_loaded_runtime("a-current-rebuild")
        .await
        .is_some());

    // Every published `task_interrupted_on_restart` event for `a-current-rebuild`
    // must carry authoritative Current qualification accepted by `live_frame`.
    let mut validated_live_frames = 0usize;
    while let Ok(published) = rx.try_recv() {
        if published.agent_id.as_deref() == Some("a-current-rebuild")
            && published.event.kind == "task_interrupted_on_restart"
        {
            let frame = stream_scope
                .live_frame(&published)
                .expect("rebuilt CurrentReadWrites must preserve live event qualification");
            assert_eq!(frame.event().id, published.event.id);
            validated_live_frames += 1;
        }
    }
    assert_eq!(
        validated_live_frames, 1,
        "expected exactly one qualified task_interrupted_on_restart live frame"
    );
    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn bootstrap_wait_timeout_still_completes_post_commit_quarantine_and_fencing() {
    let (_home, host) = canonical_test_host();
    seed_observed_startup_owner(&host, "a-timeout-post-commit").await;
    seed_observed_startup_owner(&host, "b-healthy").await;
    let incarnation = host
        .active_agent_identity("a-timeout-post-commit")
        .unwrap()
        .incarnation;
    let host = restart_fixture_host(host).await;

    // Gate `runtime.bootstrap.tasks` for `a-timeout-post-commit` so the short
    // per-agent bootstrap wait timeout expires FIRST, then release the gate so
    // the background bootstrap commits SQL and fails with a persistent local
    // post-commit fault.
    let reached_tasks = Arc::new(tokio::sync::Notify::new());
    let release_tasks = Arc::new(tokio::sync::Notify::new());
    let reached_hook = reached_tasks.clone();
    let release_hook = release_tasks.clone();
    *host
        .inner
        .startup_recovery_agent_timeout_override
        .lock()
        .unwrap() = Some(std::time::Duration::from_millis(80));
    host.set_post_commit_fault_hooks_for_test(
        "a-timeout-post-commit",
        Some(PostCommitFaultHooks {
            on_install: Some(Arc::new(|_scope, _op_id| {
                vec![PostCommitInjectedDomainFault::LocalDomain {
                    domain: CommittedPublicationDomainTag::Task,
                    raw_error_message: "timeout-post-commit-fault".into(),
                }]
            })),
            on_rebuild: Some(Arc::new(|_scope, _op_id, _attempt| {
                PostCommitInjectedRebuildFault::LocalRebuildFailure {
                    raw_error_message: "timeout-post-commit-rebuild-failed".into(),
                }
            })),
        }),
    );

    let obs = StartupObservation::with_id("startup_timeout_post_commit_5593".into())
        .with_test_hook(Arc::new(move |observation, phase| {
            let reached_hook = reached_hook.clone();
            let release_hook = release_hook.clone();
            Box::pin(async move {
                if phase == "runtime.bootstrap.tasks"
                    && observation.agent_id.as_deref() == Some("a-timeout-post-commit")
                {
                    reached_hook.notify_one();
                    release_hook.notified().await;
                }
                Ok(())
            })
        }));
    host.begin_quarantine_report(&obs).await;

    let recover_handle = tokio::spawn({
        let host = host.clone();
        let obs = obs.clone();
        async move { host.recover_startup_observed(&obs).await }
    });
    reached_tasks.notified().await;
    // Wait for recovery to hit timeout and return while `a-timeout-post-commit` is still gated.
    recover_handle
        .await
        .unwrap()
        .expect("startup recovery must isolate timed-out candidate and continue");
    assert!(host.try_get_loaded_runtime("b-healthy").await.is_some());
    assert_eq!(
        host.inner
            .runtimes
            .read()
            .await
            .quarantines
            .entry("a-timeout-post-commit", incarnation),
        Some((
            QuarantineStage::StartupRecovery,
            QuarantineReason::StartupRecoveryTimeout
        ))
    );

    // Release the bootstrap gate: the host-owned post-timeout observer must
    // upgrade the entry to `CommittedPublicationRequiresPreparation`, remove
    // the instance from `runtimes.agents`, and fence the old owner epoch.
    release_tasks.notify_one();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let entry = host
            .inner
            .runtimes
            .read()
            .await
            .quarantines
            .entry("a-timeout-post-commit", incarnation);
        let unloaded = host
            .try_get_loaded_runtime("a-timeout-post-commit")
            .await
            .is_none();
        if entry
            == Some((
                QuarantineStage::StartupRecovery,
                QuarantineReason::CommittedPublicationRequiresPreparation,
            ))
            && unloaded
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "post-timeout observer did not upgrade to post-commit quarantine and fence: entry={entry:?} unloaded={unloaded}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let current_owner = host
        .inner
        .mutation_owners
        .current_owner("a-timeout-post-commit", incarnation)
        .unwrap();
    assert!(current_owner.owner_epoch() >= 2);
    assert!(current_owner.capture().unwrap().is_none());
    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn explicit_retry_fencing_and_unsafe_failures_preserve_quarantine_and_close_host_admission() {
    // Subcase A: Fencing failure during explicit retry preserves the pre-existing
    // quarantine entry (never deletes it) AND closes host admission + drains.
    {
        let (_home, host) = canonical_test_host();
        seed_post_commit_owner_with_tasks(&host, "a-retry-fence", &["task-rf-1", "task-rf-2"])
            .await;
        let incarnation = host
            .active_agent_identity("a-retry-fence")
            .unwrap()
            .incarnation;
        let host = restart_fixture_host(host).await;
        host.set_post_commit_fault_hooks_for_test(
            "a-retry-fence",
            Some(PostCommitFaultHooks {
                on_install: Some(Arc::new(|_scope, _op_id| {
                    vec![PostCommitInjectedDomainFault::LocalDomain {
                        domain: CommittedPublicationDomainTag::Task,
                        raw_error_message: "retry-fence-local-fault".into(),
                    }]
                })),
                on_rebuild: Some(Arc::new(|_scope, _op_id, _attempt| {
                    PostCommitInjectedRebuildFault::LocalRebuildFailure {
                        raw_error_message: "retry-fence-rebuild-failed".into(),
                    }
                })),
            }),
        );
        let obs = StartupObservation::with_id("startup_retry_fence_5593".into());
        host.begin_quarantine_report(&obs).await;
        host.recover_startup_observed(&obs).await.unwrap();
        assert!(
            host.agent_is_quarantined("a-retry-fence", incarnation)
                .await
        );

        // Inject a fencing failure for the explicit retry attempt.
        host.set_post_commit_quarantine_fencing_fault_for_test(
            "a-retry-fence",
            Some("retry-fencing-failed".into()),
        );
        let err = host
            .retry_quarantine_for_incarnation("a-retry-fence", Some(incarnation))
            .await
            .err()
            .expect("fencing failure on explicit retry must return hard error");
        assert!(
            format!("{err:?}").contains("committed") || format!("{err:#}").contains("committed"),
            "unexpected retry fencing error: {err:#}"
        );
        // Existing quarantine entry was preserved (not deleted by fencing rollback).
        assert!(
            host.agent_is_quarantined("a-retry-fence", incarnation).await,
            "fencing failure during explicit retry must NOT delete the pre-existing quarantine entry"
        );
        // Host admission is now closed after hard-failure escalation.
        let admit_err = host
            .activate_agent("a-retry-fence", RuntimeActivationReason::OperatorControl)
            .await
            .err()
            .expect("host admission must close after explicit retry hard failure");
        assert!(
            admit_err.downcast_ref::<RuntimeAdmissionClosed>().is_some(),
            "expected RuntimeAdmissionClosed after hard failure, got: {admit_err:#}"
        );
    }

    // Subcase B: Shared-storage hard failure during explicit retry closes host admission and drains.
    {
        let (_home, host) = canonical_test_host();
        seed_post_commit_owner_with_tasks(&host, "a-retry-shared", &["task-rs-1", "task-rs-2"])
            .await;
        let incarnation = host
            .active_agent_identity("a-retry-shared")
            .unwrap()
            .incarnation;
        let host = restart_fixture_host(host).await;
        host.set_post_commit_fault_hooks_for_test(
            "a-retry-shared",
            Some(PostCommitFaultHooks {
                on_install: Some(Arc::new(|_scope, _op_id| {
                    vec![PostCommitInjectedDomainFault::LocalDomain {
                        domain: CommittedPublicationDomainTag::Work,
                        raw_error_message: "retry-shared-initial-local".into(),
                    }]
                })),
                on_rebuild: Some(Arc::new(|_scope, _op_id, _attempt| {
                    PostCommitInjectedRebuildFault::LocalRebuildFailure {
                        raw_error_message: "retry-shared-initial-rebuild".into(),
                    }
                })),
            }),
        );
        let obs = StartupObservation::with_id("startup_retry_shared_5593".into());
        host.begin_quarantine_report(&obs).await;
        host.recover_startup_observed(&obs).await.unwrap();
        assert!(
            host.agent_is_quarantined("a-retry-shared", incarnation)
                .await
        );

        // On explicit retry, inject a shared-storage failure during rebuild.
        host.set_post_commit_fault_hooks_for_test(
            "a-retry-shared",
            Some(PostCommitFaultHooks {
                on_install: Some(Arc::new(|_scope, _op_id| {
                    vec![PostCommitInjectedDomainFault::LocalDomain {
                        domain: CommittedPublicationDomainTag::Work,
                        raw_error_message: "retry-shared-local".into(),
                    }]
                })),
                on_rebuild: Some(Arc::new(|_scope, _op_id, _attempt| {
                    PostCommitInjectedRebuildFault::SharedStorageFailure {
                        raw_error_message: "retry-shared-sqlite-ioerr".into(),
                    }
                })),
            }),
        );
        let err = host
            .retry_quarantine_for_incarnation("a-retry-shared", Some(incarnation))
            .await
            .err()
            .expect("shared-storage failure on explicit retry must return hard error");
        let _ = err;
        let admit_err = host
            .activate_agent("a-retry-shared", RuntimeActivationReason::OperatorControl)
            .await
            .err()
            .expect("host admission must close after shared-storage hard failure on retry");
        assert!(
            admit_err.downcast_ref::<RuntimeAdmissionClosed>().is_some(),
            "expected RuntimeAdmissionClosed after shared-storage hard failure, got: {admit_err:#}"
        );
    }
}

#[tokio::test]
async fn post_timeout_observer_closes_host_admission_on_non_committed_hard_error() {
    let (_home, host) = canonical_test_host();
    seed_post_commit_owner_with_message(&host, "a-timeout-hard").await;
    let incarnation = host
        .active_agent_identity("a-timeout-hard")
        .unwrap()
        .incarnation;
    let host = restart_fixture_host(host).await;
    *host
        .inner
        .startup_recovery_agent_timeout_override
        .lock()
        .unwrap() = Some(Duration::from_millis(60));

    let obs = StartupObservation::with_id("startup_timeout_non_committed_hard".into())
        .with_test_hook(Arc::new(|_, phase| {
            Box::pin(async move {
                if phase == "runtime.bootstrap.tasks" {
                    tokio::time::sleep(Duration::from_millis(160)).await;
                    anyhow::bail!("fixture post-timeout unclassified hard failure");
                }
                Ok(())
            })
        }));
    let ((), capture) = run_with_captured_logs(async {
        host.begin_quarantine_report(&obs).await;
        host.recover_startup_observed(&obs).await.unwrap();

        // Initially timed out into StartupRecoveryTimeout while background bootstrap still runs.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            let err = host
                .activate_agent("a-timeout-hard", RuntimeActivationReason::OperatorControl)
                .await
                .err();
            if err
                .as_ref()
                .and_then(|e| e.downcast_ref::<RuntimeAdmissionClosed>())
                .is_some()
            {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "post-timeout observer did not close host admission after non-committed hard error (incarnation={incarnation}): last_err={err:?}"
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await;

    let hard_lines: Vec<String> = capture
        .snapshot()
        .into_iter()
        .filter(|line| line.contains("disposition=hard_failure"))
        .collect();
    assert!(
        !hard_lines.is_empty(),
        "missing hard_failure log in post-timeout observer: {}",
        capture.joined()
    );
    for line in &hard_lines {
        assert!(
            !line.contains("fixture post-timeout unclassified hard failure"),
            "post-timeout observer leaked raw error text: {line}"
        );
    }
}

#[tokio::test]
async fn deferred_bootstrap_gate_closes_host_admission_on_non_committed_hard_error() {
    let (_home, host) = canonical_test_host();
    let host = restart_fixture_host(host).await;
    let default_id = host.config().default_agent_id.clone();
    host.inner
        .bootstrap_provider_active
        .store(true, Ordering::Release);

    let obs = StartupObservation::with_id("startup_deferred_gate_non_committed_hard".into())
        .with_test_hook(Arc::new(|_, phase| {
            Box::pin(async move {
                if phase == "runtime.bootstrap.tasks" {
                    anyhow::bail!("fixture deferred gate unclassified hard failure");
                }
                Ok(())
            })
        }));
    let ((), capture) = run_with_captured_logs(async {
        host.begin_quarantine_report(&obs).await;
        let listener = host
            .bind_primary_listener_for_serve(&obs, "127.0.0.1:0")
            .await
            .expect("listen-first bind should succeed before deferred gate resolves");
        host.prepare_default_runtime_for_serve_observed(&obs)
            .await
            .expect("bootstrap mode defers the default bootstrap gate");

        // Release onboarding readiness so the deferred default bootstrap gate runs
        // and encounters the unclassified hard error.
        host.inner
            .bootstrap_provider_active
            .store(false, Ordering::Release);
        host.inner.bootstrap_ready_notify.notify_waiters();

        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            let err = host
                .activate_agent(&default_id, RuntimeActivationReason::OperatorControl)
                .await
                .err();
            if err
                .as_ref()
                .and_then(|e| e.downcast_ref::<RuntimeAdmissionClosed>())
                .is_some()
            {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "deferred bootstrap gate did not close host admission after non-committed hard error: last_err={err:?}"
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }

        drop(listener);
    })
    .await;

    let hard_lines: Vec<String> = capture
        .snapshot()
        .into_iter()
        .filter(|line| line.contains("disposition=hard_failure"))
        .collect();
    assert!(
        !hard_lines.is_empty(),
        "missing hard_failure log in deferred bootstrap gate: {}",
        capture.joined()
    );
    for line in &hard_lines {
        assert!(
            !line.contains("fixture deferred gate unclassified hard failure"),
            "deferred bootstrap gate leaked raw error text: {line}"
        );
    }
}
