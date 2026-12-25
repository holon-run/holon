#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn agent_message_wait_preserves_caller_attribution_with_late_status() {
    for (use_wait, caller_authority) in [
        (false, AuthorityClass::OperatorInstruction),
        (false, AuthorityClass::RuntimeInstruction),
        (true, AuthorityClass::RuntimeInstruction),
        (true, AuthorityClass::OperatorInstruction),
    ] {
        struct GateProvider {
            started: Arc<Notify>,
            release: Arc<Notify>,
            gated: AtomicBool,
            peer_gate: AtomicBool,
            peer_started: Notify,
            peer_release: Notify,
        }
        #[async_trait]
        impl AgentProvider for GateProvider {
            async fn complete_turn(
                &self,
                request: ProviderTurnRequest,
            ) -> anyhow::Result<ProviderTurnResponse> {
                if !self.gated.swap(true, Ordering::SeqCst) {
                    self.started.notify_one();
                    self.release.notified().await;
                } else if self.peer_gate.load(Ordering::SeqCst) {
                    self.peer_started.notify_one();
                    self.peer_release.notified().await;
                }
                StubProvider::new("issue-3484-fixture-done")
                    .complete_turn(request)
                    .await
            }
        }
        let home = tempdir().unwrap();
        write_test_model_config(home.path());
        let mut config = AppConfig::load_with_home(Some(home.path().to_path_buf())).unwrap();
        config.user_home_dir = Some(home.path().to_path_buf());
        let provider = Arc::new(GateProvider {
            started: Arc::new(Notify::new()),
            release: Arc::new(Notify::new()),
            gated: AtomicBool::new(false),
            peer_gate: AtomicBool::new(false),
            peer_started: Notify::new(),
            peer_release: Notify::new(),
        });
        config.default_agent_id = "default".into();
        // The test runner may itself be hosted with HOLON_AGENT_ID set, which
        // would mark this synthetic default as explicitly configured and fail
        // lookup.
        config.default_agent_explicitly_configured = false;
        let host = RuntimeHost::new_with_provider(config, provider.clone()).unwrap();
        let parent = host.default_runtime().await.unwrap();
        parent
            .enqueue(MessageEnvelope::new(
                "default",
                MessageKind::OperatorPrompt,
                MessageOrigin::Operator {
                    actor_id: None,
                    actor_display_name: None,
                },
                AuthorityClass::OperatorInstruction,
                Priority::Normal,
                MessageBody::Text {
                    text: "issue-3484-parent-gate".into(),
                },
            ))
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(10), provider.started.notified())
            .await
            .unwrap_or_else(|error| {
                panic!(
                    "parent provider did not start: {error:?}; state={:?}; events={:?}",
                    parent.storage().read_agent().unwrap(),
                    parent.storage().read_recent_events(10).unwrap()
                )
            });
        let parent_turn_id = parent.agent_state().await.unwrap().current_turn_id.unwrap();
        let created = parent
            .agent_invocation_service()
            .invoke(InvokeAgentRequest {
                target: InvokeAgentTarget::NewSubagent {
                    template: None,
                    name: None,
                    workspace_mode: ChildAgentWorkspaceMode::Inherit,
                    model_resolution: Some(inherited_model_resolution("openai", "gpt-5.4")),
                },
                message: "bootstrap peer".into(),
                authority_class: AuthorityClass::OperatorInstruction,
            })
            .await
            .unwrap();
        assert_eq!(
            wait_for_terminal_task(&parent, &created.task_handle.task_id)
                .await
                .status,
            TaskStatus::Completed
        );
        let child = host.get_or_create_agent(&created.agent_id).await.unwrap();
        // Hold the replying turn open across async target activation.
        provider.peer_gate.store(true, Ordering::SeqCst);
        let receipt = parent
            .agent_invocation_service()
            .invoke(InvokeAgentRequest {
                target: InvokeAgentTarget::ExistingAgent {
                    reply_timeout_ms: None,
                    agent_id: created.agent_id,
                },
                message: "check and reply".into(),
                authority_class: AuthorityClass::OperatorInstruction,
            })
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(10), provider.peer_started.notified())
            .await
            .expect("peer must enter its replying turn");
        let task_id = &receipt.task_handle.task_id;
        let registration = if use_wait {
            Some(
                parent
                    .register_wait_for(
                        "default",
                        None,
                        crate::runtime::WaitForWakeKind::TaskResult,
                        Some(task_id.clone()),
                        "issue-3484 real peer reply wait".into(),
                        None,
                    )
                    .await
                    .unwrap(),
            )
        } else {
            None
        };
        for index in 0..3 {
            child
                .agent_messaging_service()
                .send(
                    AgentMessageSendRequest {
                        target_agent_id: "default".into(),
                        content: MessageBody::Text {
                            text: format!("peer report {index}"),
                        },
                        client_idempotency_key: format!("issue-3484-report-{index}"),
                        correlation_id: None,
                        causation_id: None,
                        requested_priority: Some(Priority::Normal),
                        forward: false,
                        reply_context_id: None,
                    },
                    caller_authority,
                )
                .await
                .unwrap();
        }
        provider.peer_gate.store(false, Ordering::SeqCst);
        provider.peer_release.notify_one();
        let terminal = wait_for_terminal_task(&parent, task_id).await;
        assert_eq!(terminal.status, TaskStatus::Completed);
        assert!(terminal.work_item_id.is_none());
        let detail = terminal.detail.as_ref().unwrap();
        assert_eq!(detail["business_completion"], false);
        assert_eq!(detail["reply_content_source"], "original_message");
        let reply = parent
            .storage()
            .read_message_by_id(detail["message_id"].as_str().unwrap())
            .unwrap()
            .unwrap();
        assert_eq!(reply.authority_class, AuthorityClass::RuntimeInstruction);
        let delivery = parent
            .runtime_db()
            .agent_message_deliveries()
            .latest_for_message(&reply.id)
            .unwrap()
            .unwrap();
        assert_eq!(delivery.caller.authority_class, caller_authority);
        assert_eq!(
            delivery.message_authority_version,
            Some(crate::types::AgentMessageAuthorityVersion::DerivedV1)
        );
        assert_eq!(
            reply.body,
            MessageBody::Text {
                text: "peer report 0".into()
            }
        );
        assert_eq!(
            terminal
                .rejoin_fence()
                .unwrap()
                .source
                .parent_turn_id()
                .unwrap(),
            parent_turn_id
        );
        let messages = parent.storage().read_recent_messages(30).unwrap();
        let status = messages
            .iter()
            .find(|message| {
                message.kind == MessageKind::TaskStatus
                    && matches!(&message.origin, MessageOrigin::Task { task_id: id } if id == task_id)
            })
            .expect("real monitor should enqueue its started status")
            .clone();
        assert_eq!(status.authority_class, AuthorityClass::OperatorInstruction);
        assert_eq!(status.priority, Priority::Background);
        assert_eq!(
            parent
                .runtime_db()
                .queue_entries()
                .latest(&status.id)
                .unwrap()
                .unwrap()
                .status,
            QueueEntryStatus::Queued
        );
        let result_id = format!("message:agent-message-wait:{task_id}");
        println!(
            "3484 matrix: use_wait={use_wait}, caller_authority={caller_authority:?}, wait={:?}",
            registration.as_ref().map(|registration| parent
                .storage()
                .latest_wait_conditions_for_agent("default")
                .unwrap()
                .into_iter()
                .find(|condition| condition.id == registration.condition.id)
                .unwrap()),
        );
        provider.release.notify_one();
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if parent
                    .runtime_db()
                    .queue_entries()
                    .latest(&status.id)
                    .unwrap()
                    .unwrap()
                    .status
                    == QueueEntryStatus::Processed
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap_or_else(|error| {
            let events = parent.storage().read_recent_events(50).unwrap();
            let relevant: Vec<_> = events
                .into_iter()
                .filter(|event| {
                    matches!(
                        event.kind.as_str(),
                        "agent_runtime_loop_failed" | "queue_entry_claimed" | "queue_entry_settled"
                    )
                })
                .collect();
            panic!(
                "real message-wait matrix stalled: use_wait={use_wait}, caller_authority={caller_authority:?}, error={error:?}, events={relevant:?}"
            )
        });
        let events = parent.storage().read_recent_events(400).unwrap();
        let status_position = events
            .iter()
            .position(|event| {
                event.kind == "queue_entry_claimed"
                    && event.data["message_id"].as_str() == Some(status.id.as_str())
            })
            .unwrap();
        let result_position = events
            .iter()
            .position(|event| {
                if use_wait {
                    event.kind == "queue_entry_claimed"
                        && event.data["message_id"].as_str() == Some(result_id.as_str())
                } else {
                    event.kind == "live_input_attached"
                        && event.data["turn_id"].as_str() == Some(parent_turn_id.as_str())
                        && event.data["message_ids"].as_array().is_some_and(|ids| {
                            ids.iter().any(|id| id.as_str() == Some(result_id.as_str()))
                        })
                }
            })
            .expect("result must be admitted through its expected wait or live path");
        assert!(
            result_position < status_position,
            "result must precede late status"
        );
        if use_wait {
            let result_turn = parent
                .storage()
                .read_turn_by_id(&format!("turn:agent-message-wait:{task_id}"))
                .unwrap()
                .unwrap();
            assert_eq!(
                result_turn.terminal.unwrap().reason.as_deref(),
                Some("reducer_only/parent_turn_already_delivered")
            );
        } else {
            let parent_turn = parent
                .storage()
                .read_turn_by_id(&parent_turn_id)
                .unwrap()
                .unwrap();
            let batch = parent_turn
                .live_input_batches
                .iter()
                .find(|batch| batch.items.iter().any(|item| item.message_id == result_id))
                .expect("unwaited current-turn result must remain durably attached");
            assert!(batch.items.iter().any(|item| item.message_id == reply.id));
            assert!(parent_turn.input_message_ids.contains(&reply.id));
            assert_eq!(
                parent
                    .runtime_db()
                    .queue_entries()
                    .latest(&result_id)
                    .unwrap()
                    .unwrap()
                    .status,
                QueueEntryStatus::Interjected
            );
        }
        let stored_task = parent
            .runtime_db()
            .tasks()
            .latest(task_id)
            .unwrap()
            .unwrap();
        assert_eq!(stored_task.status, TaskStatus::Completed);
        let partition = parent
            .runtime_db()
            .transitions()
            .load_execution_protocol_state_if_initialized("default")
            .unwrap()
            .unwrap();
        assert!(!partition
            .attempts
            .values()
            .any(|attempt| { attempt.source_message_id.as_deref() == Some(status.id.as_str()) }));
        if let Some(registration) = &registration {
            let wait = parent
                .storage()
                .latest_wait_conditions_for_agent("default")
                .unwrap()
                .into_iter()
                .find(|wait| wait.id == registration.condition.id)
                .unwrap();
            assert_eq!(wait.status, WaitConditionStatus::Resolved);
            let reply_id = wait.trigger_message_id().unwrap();
            assert_ne!(reply_id, result_id);
            let reply_attempt = partition
                .attempts
                .values()
                .find(|attempt| attempt.source_message_id.as_deref() == Some(reply_id))
                .unwrap();
            use crate::domain::execution_protocol::{
                ExecutionOrigin, ExecutionSourceIdentity, ExecutionTrust, ExecutionWaitIngress,
            };
            assert_eq!(
                reply_attempt.source.identity,
                ExecutionSourceIdentity::TriggeredWait {
                    wait_id: wait.id.clone(),
                    trigger_message_id: reply_id.into(),
                    ingress: Some(ExecutionWaitIngress::RuntimeOwnedInternalFollowup),
                }
            );
            assert_eq!(reply_attempt.provenance.origin, ExecutionOrigin::System);
            assert_eq!(
                reply_attempt.provenance.trust,
                ExecutionTrust::RuntimeInstruction
            );
        }
        let result_has_attempt = partition
            .attempts
            .values()
            .any(|attempt| attempt.source_message_id.as_deref() == Some(result_id.as_str()));
        assert!(
            !result_has_attempt,
            "live-admitted or parent-delivered result must not create a new attempt"
        );
        let settlement = parent
            .runtime_db()
            .task_result_settlements()
            .latest_for_message(&result_id)
            .unwrap();
        assert!(
            settlement.is_some(),
            "result must retain its durable ledger"
        );
        println!(
                "3484 real durable evidence: task_fence={:?}; result_has_attempt={result_has_attempt}; settlement={:?}",
                stored_task.rejoin_fence().unwrap(),
                settlement.as_ref().map(|record| (
                    record.state,
                    record.disposition,
                    record.rejoin_generation,
                    record.activation_id.as_deref(),
                ))
            );
        assert!(!events
            .iter()
            .any(|event| event.kind == "agent_runtime_loop_failed"));
        println!(
                "3484 real fixture: use_wait={use_wait}; result admitted before late OperatorInstruction TaskStatus; status processed; task remains completed; no canonical result/status attempt; no loop failure"
            );
        host.shutdown().await.unwrap();
    }
}

#[cfg(any(holon_lib_test_shard = "d", holon_lib_test_shard = "core-b"))]
#[tokio::test]
async fn agent_message_wait_returns_request_bound_final_without_explicit_reply() {
    let (_home, host) = test_host();
    let parent = host.default_runtime().await.unwrap();
    parent
        .agent_creation_service()
        .create(CreateAgentRequest {
            execution_driver: None,
            acp_model: None,
            agent_id: "brief-reply-peer".into(),
            name: None,
            template: None,
            initial_message: None,
            authority_class: AuthorityClass::OperatorInstruction,
            model_resolution: Some(inherited_model_resolution("openai", "gpt-5.4")),
            lineage_parent_agent_id: None,
            inherit_parent_runtime: true,
        })
        .await
        .unwrap();
    let receipt = parent
        .agent_invocation_service()
        .invoke(InvokeAgentRequest {
            target: InvokeAgentTarget::ExistingAgent {
                reply_timeout_ms: None,
                agent_id: "brief-reply-peer".into(),
            },
            message: "answer this request without SendAgentMessage".into(),
            authority_class: AuthorityClass::OperatorInstruction,
        })
        .await
        .unwrap();
    let peer = host.get_public_agent("brief-reply-peer").await.unwrap();
    wait_for_agent_inputs_settled(&peer).await;
    let terminal = wait_for_terminal_task(&parent, &receipt.task_handle.task_id).await;
    assert_eq!(terminal.status, TaskStatus::Completed);
    assert_eq!(
        terminal.detail.as_ref().unwrap()["reply_content_source"],
        "runtime_derived_final_brief"
    );
    let message_id = terminal.detail.as_ref().unwrap()["message_id"]
        .as_str()
        .unwrap();
    let reply = parent
        .storage()
        .read_message_by_id(message_id)
        .unwrap()
        .unwrap();
    assert!(matches!(reply.origin, MessageOrigin::System { .. }));
    assert_eq!(
        reply.body,
        MessageBody::Text {
            text: "done".into()
        }
    );
    host.shutdown().await.unwrap();
}

include!("../agent_message_reply_tests.rs");

#[cfg(holon_lib_test_shard = "d")]
async fn reused_child_parent_cleanup_fixture() -> (
    tempfile::TempDir,
    RuntimeHost,
    RuntimeHandle,
    TaskRecord,
    TaskRecord,
    AgentIdentityRecord,
    AgentDeletionJob,
) {
    let (_home, host) = test_host();
    let parent = host.default_runtime().await.unwrap();
    let created = parent
        .agent_invocation_service()
        .invoke(InvokeAgentRequest {
            target: InvokeAgentTarget::NewSubagent {
                template: None,
                name: None,
                workspace_mode: ChildAgentWorkspaceMode::Inherit,
                model_resolution: Some(inherited_model_resolution("openai", "gpt-5.4")),
            },
            message: "first retained child invocation".into(),
            authority_class: AuthorityClass::OperatorInstruction,
        })
        .await
        .unwrap();
    let first = wait_for_terminal_task(&parent, &created.task_handle.task_id).await;
    assert_eq!(first.status, TaskStatus::Completed);
    let reused = parent
        .agent_invocation_service()
        .invoke(InvokeAgentRequest {
            target: InvokeAgentTarget::ExistingAgent {
                reply_timeout_ms: None,
                agent_id: created.agent_id.clone(),
            },
            message: "reuse retained child before parent cleanup".into(),
            authority_class: AuthorityClass::OperatorInstruction,
        })
        .await
        .unwrap();
    let second = wait_for_terminal_task(&parent, &reused.task_handle.task_id).await;
    assert_eq!(second.status, TaskStatus::Completed);
    let child = host.get_or_create_agent(&created.agent_id).await.unwrap();
    wait_for_agent_inputs_settled(&child).await;
    let identity = host
        .agent_identity_record(&created.agent_id)
        .unwrap()
        .unwrap();
    let job = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match host
                .begin_parent_agent_deletion(&parent, &identity.agent_id, identity.incarnation)
                .await
            {
                Ok(job) => break job,
                Err(error)
                    if error.to_string().contains("live_execution")
                        || error.to_string().contains("runtime_execution_or_wake")
                        || error.to_string().contains("queued_or_claimed_input")
                        || error.to_string().contains("resource_refresh_exit_pending")
                        || error.to_string().contains("open_execution") =>
                {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                Err(error) => panic!("unexpected cleanup rejection: {error:#}"),
            }
        }
    })
    .await
    .unwrap();
    (_home, host, parent, first, second, identity, job)
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn reused_child_parent_cleanup_preserves_both_results() {
    let (_home, host, _parent, first, second, identity, job) =
        reused_child_parent_cleanup_fixture().await;
    host.execute_deletion_job(job)
        .await
        .unwrap_or_else(|error| {
            panic!(
                "{error:#}; original deletion diagnostic={:?}",
                host.runtime_db()
                    .agent_deletions()
                    .latest_for_agent(&identity.agent_id)
                    .unwrap()
                    .unwrap()
                    .last_error
            )
        });
    assert_eq!(
        host.agent_identity_record(&identity.agent_id)
            .unwrap()
            .unwrap()
            .status,
        AgentRegistryStatus::Deleted
    );
    assert!(!host.agent_data_dir(&identity.agent_id).exists());
    assert_eq!(
        host.runtime_db()
            .tasks()
            .latest(&first.id)
            .unwrap()
            .unwrap(),
        first
    );
    assert_eq!(
        host.runtime_db()
            .tasks()
            .latest(&second.id)
            .unwrap()
            .unwrap(),
        second
    );
    host.shutdown().await.unwrap();
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn reused_child_cleanup_rejects_changed_original_message_wait_binding() {
    for scenario in [
        "delivery-incarnation",
        "delivery-correlation",
        "task-target-incarnation",
        "task-target-unknown",
        "task-recovery-incarnation",
        "parent-extra-task",
    ] {
        let (_home, host, _parent, _first, second, identity, _job) =
            reused_child_parent_cleanup_fixture().await;
        let db = host.runtime_db();
        crate::runtime_db::agent_deletion_cleanup::settle_execution(
            db,
            &identity.agent_id,
            identity.incarnation,
            Utc::now(),
        )
        .unwrap();
        let delivery_id = second.detail.as_ref().unwrap()["request_delivery_id"]
            .as_str()
            .unwrap();
        db.transaction(|tx| {
                if scenario.starts_with("delivery-") {
                    let raw: String = tx.query_row(
                        "SELECT payload_json FROM agent_message_deliveries WHERE delivery_id=?1",
                        [delivery_id], |row| row.get(0))?;
                    let mut delivery: crate::types::AgentMessageDeliveryRecord = serde_json::from_str(&raw)?;
                    if scenario == "delivery-incarnation" {
                        delivery.expected_incarnation = Some(identity.incarnation + 1);
                    } else { delivery.correlation_id = Some("unrelated-task".into()); }
                    tx.execute("UPDATE agent_message_deliveries SET payload_json=?2 WHERE delivery_id=?1",
                        rusqlite::params![delivery_id, serde_json::to_string(&delivery)?])?;
                } else if scenario.starts_with("task-") {
                    let raw: String = tx.query_row("SELECT payload_json FROM tasks WHERE task_id=?1",
                        [&second.id], |row| row.get(0))?;
                    let mut task: TaskRecord = serde_json::from_str(&raw)?;
                    if scenario == "task-recovery-incarnation" {
                        let Some(TaskRecoverySpec::AgentMessageWait { requester_incarnation, .. }) =
                            task.recovery.as_mut() else { panic!("native message wait recovery") };
                        *requester_incarnation = Some(99);
                    } else {
                        let target = &mut task.detail.as_mut().unwrap()["target"];
                        if scenario == "task-target-unknown" {
                            target.as_object_mut().unwrap().remove("incarnation");
                        } else { target["incarnation"] = json!(identity.incarnation + 1); }
                    }
                    tx.execute("UPDATE tasks SET payload_json=?2 WHERE task_id=?1",
                        rusqlite::params![second.id, serde_json::to_string(&task)?])?;
                } else {
                    use crate::runtime_db::input_mutation_receipts::{
                        lookup_input_mutation_receipt_tx, PreparedInputMutation, canonical_command_digest};
                    let raw: String = tx.query_row(
                        "SELECT prepared_json FROM input_mutation_receipts
                         WHERE json_extract(outcome_json,'$.delivery_receipt.delivery_id')=?1",
                        [delivery_id], |row| row.get(0))?;
                    let prepared: PreparedInputMutation = serde_json::from_str(&raw)?;
                    let mut receipt = lookup_input_mutation_receipt_tx(tx, &prepared)?.unwrap();
                    receipt.outcome.scopes.iter_mut().find(|s| s.scope.agent_id == second.agent_id)
                        .unwrap().install_keys.tasks.insert("unrelated-task".into());
                    let digest = canonical_command_digest(&json!({"prepared":receipt.prepared,
                        "outcome":receipt.outcome,"committed_at":receipt.committed_at}))?;
                    tx.execute("UPDATE input_mutation_receipts SET outcome_json=?2,result_digest=?3 WHERE command_nonce=?1",
                        rusqlite::params![prepared.command_nonce(), serde_json::to_string(&receipt.outcome)?, digest])?;
                }
                Ok(())
            }).unwrap();
        let before: u64 = db
            .connection()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM input_mutation_receipts", [], |r| {
                r.get(0)
            })
            .unwrap();
        let error = crate::runtime_db::agent_deletion_cleanup::export_private_history(
            db,
            &identity.agent_id,
            identity.incarnation,
        )
        .unwrap_err();
        assert!(
            format!("{error:#}").contains("shared command history"),
            "{scenario}: {error:#}"
        );
        let error = crate::runtime_db::agent_deletion_cleanup::purge_private_history(
            db,
            &identity.agent_id,
            identity.incarnation,
            Utc::now(),
        )
        .unwrap_err();
        assert!(
            format!("{error:#}").contains("shared command history"),
            "{scenario}: {error:#}"
        );
        assert_eq!(
            db.connection()
                .unwrap()
                .query_row("SELECT COUNT(*) FROM input_mutation_receipts", [], |r| r
                    .get::<_, u64>(0))
                .unwrap(),
            before
        );
        assert!(db.tasks().latest(&second.id).unwrap().is_some());
        host.shutdown().await.unwrap();
    }
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn agent_message_wait_for_existing_agent_captures_reply_before_invoke_returns() {
    let _delivery_checkpoint_test_lock = DELIVERY_CHECKPOINT_TEST_LOCK.lock().await;

    struct DeliveryCheckpointGuard;

    impl Drop for DeliveryCheckpointGuard {
        fn drop(&mut self) {
            crate::runtime::release_delivery_checkpoint();
        }
    }

    let (_home, host, parent, child, gate) =
        reply_gate_host("target final after explicit reply", false, false).await;
    let _gate_guard = ReplyGateReleaseGuard(gate.clone());
    let parent_agent_id = parent
        .agent_summary()
        .await
        .unwrap()
        .identity
        .agent_id
        .clone();

    crate::runtime::enable_delivery_checkpoint("reply-gate-peer");
    let _checkpoint_guard = DeliveryCheckpointGuard;
    let parent_for_invoke = parent.clone();
    let mut invocation = tokio::spawn(async move {
        parent_for_invoke
            .agent_invocation_service()
            .invoke(InvokeAgentRequest {
                target: InvokeAgentTarget::ExistingAgent {
                    reply_timeout_ms: None,
                    agent_id: "reply-gate-peer".into(),
                },
                message: "second invocation".into(),
                authority_class: AuthorityClass::OperatorInstruction,
            })
            .await
    });

    tokio::time::timeout(
            Duration::from_secs(30),
            async {
                tokio::select! {
                    () = crate::runtime::wait_for_delivery_checkpoint() => {}
                    completed = &mut invocation => {
                        panic!("existing-agent invocation ended before its receipt checkpoint: {completed:?}");
                    }
                }
            },
        )
        .await
        .expect("existing-agent delivery should reach its receipt checkpoint");
    tokio::time::timeout(Duration::from_secs(10), gate.started.notified())
        .await
        .expect("target must reach its completion gate before explicit reply admission");
    assert!(!invocation.is_finished(), "Invoke must still be paused");
    let response = tokio::time::timeout(
        Duration::from_secs(30),
        send_agent_message(
            &child,
            &parent_agent_id,
            "reply-before-invoke-returns",
            "fast reply",
        ),
    )
    .await
    .expect("fast reply admission should finish while receipt attachment is paused");
    assert_eq!(
        response.outcome,
        crate::types::AgentMessageDeliveryOutcome::Accepted
    );
    assert!(
        !invocation.is_finished(),
        "reply must precede Invoke return"
    );

    crate::runtime::release_delivery_checkpoint();
    let receipt = tokio::time::timeout(Duration::from_secs(30), invocation)
        .await
        .expect("Invoke should finish after receipt checkpoint release")
        .unwrap()
        .unwrap();
    assert_eq!(receipt.task_handle.task_kind, AGENT_MESSAGE_WAIT_TASK_KIND);
    let terminal = wait_for_terminal_task(&parent, &receipt.task_handle.task_id).await;
    assert_eq!(terminal.status, TaskStatus::Completed);
    let detail = terminal.detail.as_ref().unwrap();
    let request_delivery_id = detail["request_delivery_id"].as_str().unwrap();
    let request_record = host
        .runtime_db()
        .agent_message_deliveries()
        .latest(request_delivery_id)
        .unwrap()
        .unwrap();
    let request_rowid = host
        .runtime_db()
        .agent_message_deliveries()
        .rowid(request_delivery_id)
        .unwrap()
        .unwrap();
    let response_rowid = host
        .runtime_db()
        .agent_message_deliveries()
        .rowid(&response.delivery_id)
        .unwrap()
        .unwrap();
    let request_message = child
        .storage()
        .read_message_by_id(&request_record.message_id.unwrap())
        .unwrap()
        .unwrap();
    let expectation = request_message
        .metadata
        .as_ref()
        .and_then(|metadata| metadata.get("agent_message_reply_expectation"))
        .unwrap();
    assert_eq!(expectation["mode"], "required");
    assert_eq!(expectation["sender_agent_id"], parent_agent_id);
    assert_eq!(expectation["waiting_task_id"], receipt.task_handle.task_id);
    assert_eq!(expectation["request_message_id"], request_message.id);
    assert_eq!(expectation["request_delivery_id"], request_delivery_id);
    let response_message_id = host
        .runtime_db()
        .agent_message_deliveries()
        .latest(&response.delivery_id)
        .unwrap()
        .unwrap()
        .message_id
        .unwrap();
    let response_message = parent
        .storage()
        .read_message_by_id(&response_message_id)
        .unwrap()
        .unwrap();
    assert!(response_message
        .metadata
        .as_ref()
        .and_then(|metadata| metadata.get("agent_message_reply_expectation"))
        .is_none());
    assert!(response_rowid > request_rowid);
    assert_eq!(detail["message_wait_after_delivery_rowid"], request_rowid);
    assert_eq!(
            detail["response_delivery_id"],
            response.delivery_id,
            "terminal detail response_delivery_id mismatch for task {} (reply_content_source={:?}, message_wait_satisfied={:?})",
            receipt.task_handle.task_id,
            detail["reply_content_source"].as_str(),
            detail["message_wait_satisfied"],
        );
    assert_eq!(detail["message_wait_satisfied"], true);
    let outcome = reply_outcome(&host, &terminal.id);
    assert_eq!(outcome["reply"]["kind"], "explicit");
    assert_eq!(outcome["reply"]["delivery_id"], response.delivery_id);
    assert_eq!(outcome["reply"]["message_id"], response_message_id);
    assert_eq!(outcome["request_delivery_id"], request_delivery_id);

    gate.release.notify_one();
    wait_for_agent_inputs_settled(&child).await;
    wait_for_agent_inputs_settled(&parent).await;
    assert_eq!(reply_outcome(&host, &terminal.id), outcome);
    assert!(parent
        .storage()
        .read_message_by_id(&format!("message:agent-final-brief-reply:{}", terminal.id))
        .unwrap()
        .is_none());
    assert_eq!(reply_outcome_count(&host, &terminal.id), 1);
    assert_eq!(reply_result_count(&host, &terminal.id), 1);
    host.shutdown().await.unwrap();
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn agent_message_wait_recovery_reuses_the_persisted_delivery() {
    let _delivery_checkpoint_test_lock = DELIVERY_CHECKPOINT_TEST_LOCK.lock().await;

    struct DeliveryCheckpointGuard;

    impl Drop for DeliveryCheckpointGuard {
        fn drop(&mut self) {
            crate::runtime::release_delivery_checkpoint();
        }
    }

    let (_home, host) = test_host();
    let parent = host.default_runtime().await.unwrap();
    host.create_named_agent("message-wait-recovery", None)
        .await
        .unwrap();
    let target = host
        .get_public_agent("message-wait-recovery")
        .await
        .unwrap();
    let parent_agent_id = parent
        .agent_summary()
        .await
        .unwrap()
        .identity
        .agent_id
        .clone();
    let receipt = parent
        .agent_invocation_service()
        .invoke(InvokeAgentRequest {
            target: InvokeAgentTarget::ExistingAgent {
                reply_timeout_ms: None,
                agent_id: "message-wait-recovery".into(),
            },
            message: "persist this request once".into(),
            authority_class: AuthorityClass::OperatorInstruction,
        })
        .await
        .unwrap();
    let task = parent
        .storage()
        .latest_task_record(&receipt.task_handle.task_id)
        .unwrap()
        .unwrap();
    let (request_delivery_id, request_rowid) = match task.recovery.as_ref().unwrap() {
        TaskRecoverySpec::AgentMessageWait {
            delivery_id: Some(delivery_id),
            after_delivery_rowid: Some(after_delivery_rowid),
            ..
        } => (delivery_id.clone(), *after_delivery_rowid),
        recovery => panic!("unexpected message wait recovery: {recovery:?}"),
    };
    parent
        .abort_async_task_monitor_for_test(&receipt.task_handle.task_id)
        .await;

    crate::runtime::enable_delivery_checkpoint("message-wait-recovery");
    let _checkpoint_guard = DeliveryCheckpointGuard;
    let (reattached, remaining) = tokio::time::timeout(
        Duration::from_millis(500),
        parent.recover_supervised_child_tasks(vec![task]),
    )
    .await
    .expect("recovery with a persisted cursor must not resend the request")
    .unwrap();
    assert_eq!(reattached.len(), 1);
    assert!(remaining.is_empty());

    wait_for_agent_inputs_settled(&target).await;
    let response = send_agent_message(
        &target,
        &parent_agent_id,
        "message-wait-recovery-response",
        "recovered response",
    )
    .await;
    let terminal = wait_for_terminal_task(&parent, &receipt.task_handle.task_id).await;
    assert_eq!(terminal.status, TaskStatus::Completed);
    let detail = terminal.detail.unwrap();
    assert_eq!(detail["request_delivery_id"], request_delivery_id);
    assert_eq!(detail["message_wait_after_delivery_rowid"], request_rowid);
    if detail["reply_content_source"] == "runtime_derived_final_brief" {
        assert!(detail["reply_source"]["brief_id"].is_string());
    } else {
        assert_eq!(detail["response_delivery_id"], response.delivery_id);
    }
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn cancelling_agent_message_wait_does_not_stop_the_target_or_late_messages() {
    struct PendingTarget {
        started: Notify,
    }
    #[async_trait]
    impl AgentProvider for PendingTarget {
        async fn complete_turn(
            &self,
            _request: ProviderTurnRequest,
        ) -> anyhow::Result<ProviderTurnResponse> {
            self.started.notify_one();
            std::future::pending().await
        }
    }
    let _home = tempdir().unwrap();
    write_test_model_config(_home.path());
    let mut config = AppConfig::load_with_home(Some(_home.path().to_path_buf())).unwrap();
    config.user_home_dir = Some(_home.path().to_path_buf());
    // The test runner may itself be hosted with HOLON_AGENT_ID set, which
    // would mark this synthetic default as explicitly configured and fail
    // lookup.
    config.default_agent_id = "default".into();
    config.default_agent_explicitly_configured = false;
    let provider = Arc::new(PendingTarget {
        started: Notify::new(),
    });
    let host = RuntimeHost::new_with_provider(config, provider.clone()).unwrap();
    let parent = host.default_runtime().await.unwrap();
    host.create_named_agent("message-wait-cancel", None)
        .await
        .unwrap();
    let target = host.get_public_agent("message-wait-cancel").await.unwrap();
    let parent_agent_id = parent
        .agent_summary()
        .await
        .unwrap()
        .identity
        .agent_id
        .clone();
    let receipt = parent
        .agent_invocation_service()
        .invoke(InvokeAgentRequest {
            target: InvokeAgentTarget::ExistingAgent {
                reply_timeout_ms: None,
                agent_id: "message-wait-cancel".into(),
            },
            message: "wait until cancelled".into(),
            authority_class: AuthorityClass::OperatorInstruction,
        })
        .await
        .unwrap();

    tokio::time::timeout(Duration::from_secs(10), provider.started.notified())
        .await
        .expect("the late reply must originate from a live target execution");
    let stopped = parent
        .stop_task(
            &receipt.task_handle.task_id,
            &AuthorityClass::OperatorInstruction,
        )
        .await
        .unwrap();
    assert_eq!(stopped.status, TaskStatus::Cancelled);
    assert_eq!(stopped.kind, TaskKind::AgentMessageWait);
    assert_eq!(
        target.agent_summary().await.unwrap().identity.status,
        AgentRegistryStatus::Active
    );

    let response = send_agent_message(
        &target,
        &parent_agent_id,
        "late-message-after-cancel",
        "late but still durable",
    )
    .await;
    assert_eq!(response.outcome, AgentMessageDeliveryOutcome::Accepted);
    let response_message_id = host
        .runtime_db()
        .agent_message_deliveries()
        .latest(&response.delivery_id)
        .unwrap()
        .unwrap()
        .message_id
        .unwrap();
    assert_eq!(
        parent
            .storage()
            .read_message_by_id(&response_message_id)
            .unwrap()
            .unwrap()
            .body,
        MessageBody::Text {
            text: "late but still durable".into()
        }
    );
    let terminal = parent
        .storage()
        .latest_task_record(&receipt.task_handle.task_id)
        .unwrap()
        .unwrap();
    assert_eq!(terminal.status, TaskStatus::Cancelled);
    host.shutdown().await.unwrap();
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn concurrent_existing_agent_waits_share_the_first_later_message() {
    // Keep explicit shared-channel observation separate from final-brief replies.
    let (_home, host) = test_host_with_silent_peer("concurrent-reply-target");
    let parent = host.default_runtime().await.unwrap();
    host.create_named_agent("concurrent-reply-target", None)
        .await
        .unwrap();
    let child = host
        .get_public_agent("concurrent-reply-target")
        .await
        .unwrap();

    let first_service = parent.agent_invocation_service();
    let second_service = parent.agent_invocation_service();
    let first = first_service.invoke(InvokeAgentRequest {
        target: InvokeAgentTarget::ExistingAgent {
            reply_timeout_ms: None,
            agent_id: "concurrent-reply-target".into(),
        },
        message: "first concurrent invocation".into(),
        authority_class: AuthorityClass::OperatorInstruction,
    });
    let second = second_service.invoke(InvokeAgentRequest {
        target: InvokeAgentTarget::ExistingAgent {
            reply_timeout_ms: None,
            agent_id: "concurrent-reply-target".into(),
        },
        message: "second concurrent invocation".into(),
        authority_class: AuthorityClass::OperatorInstruction,
    });
    let (first, second) = tokio::join!(first, second);
    let first = first.unwrap();
    let second = second.unwrap();
    let parent_agent_id = parent
        .agent_summary()
        .await
        .unwrap()
        .identity
        .agent_id
        .clone();
    wait_for_agent_inputs_settled(&child).await;
    let response = send_agent_message(
        &child,
        &parent_agent_id,
        "shared-concurrent-response",
        "one message for the shared channel",
    )
    .await;
    let first_task = wait_for_terminal_task(&parent, &first.task_handle.task_id).await;
    let second_task = wait_for_terminal_task(&parent, &second.task_handle.task_id).await;
    assert_eq!(first_task.status, TaskStatus::Completed);
    assert_eq!(second_task.status, TaskStatus::Completed);

    let first_detail = first_task.detail.as_ref().unwrap();
    let second_detail = second_task.detail.as_ref().unwrap();
    assert_eq!(first_detail["response_delivery_id"], response.delivery_id);
    assert_eq!(second_detail["response_delivery_id"], response.delivery_id);
    assert_ne!(
        first_detail["request_delivery_id"],
        second_detail["request_delivery_id"]
    );
    assert_eq!(first_detail["business_completion"], false);
    assert_eq!(second_detail["business_completion"], false);
}

// Settlement batches require Tasks created under a real parent Turn.
// Reuse the same claim/Start and silent-settlement fixture for both limits.
struct SharedReplyParentGateProvider {
    started: Notify,
    release: Notify,
    first: AtomicBool,
    target_started: Notify,
    target_release: Notify,
    target_first: AtomicBool,
    observed_requests:
        std::sync::Mutex<std::collections::BTreeMap<Option<String>, Vec<serde_json::Value>>>,
}
#[async_trait]
impl AgentProvider for SharedReplyParentGateProvider {
    async fn complete_turn(
        &self,
        request: ProviderTurnRequest,
    ) -> anyhow::Result<ProviderTurnResponse> {
        // Observe actual request text; ProviderTurnRequest has no input or Turn ID fields.
        let metadata = |text: &str| {
            let mut after_input_header = false;
            text.lines()
                .filter_map(|line| {
                    let selected = after_input_header
                        || [
                            "Current input",
                            "current_input",
                            "result_identity:",
                            "task_id:",
                            "message_id",
                            "source_ref:",
                            "turn_id",
                            "turn_index:",
                            "input_message_ids:",
                            "trigger:",
                            "provenance:",
                        ]
                        .iter()
                        .any(|key| line.contains(key));
                    after_input_header = line.trim() == "Current input:";
                    selected.then(|| line.to_owned())
                })
                .collect::<Vec<_>>()
        };
        let conversation_metadata = request
            .conversation
            .iter()
            .map(|message| match message {
                crate::provider::ConversationMessage::UserText(text) => metadata(text),
                crate::provider::ConversationMessage::UserBlocks(blocks) => blocks
                    .iter()
                    .flat_map(|block| metadata(&block.text))
                    .collect(),
                _ => Vec::new(),
            })
            .collect::<Vec<_>>();
        self.observed_requests
            .lock()
            .unwrap()
            .entry(
                request
                    .prompt_frame
                    .cache
                    .as_ref()
                    .map(|cache| cache.agent_id.clone()),
            )
            .or_default()
            .push(serde_json::json!({
                "continuation_scope_id": request
                    .continuation_scope_id
                    .as_ref()
                    .map(|scope| scope.as_str()),
                "prompt_frame.system_blocks": request.prompt_frame.system_blocks
                    .iter().flat_map(|block| metadata(&block.text)).collect::<Vec<_>>(),
                "prompt_frame.context_blocks": request.prompt_frame.context_blocks
                    .iter().flat_map(|block| metadata(&block.text)).collect::<Vec<_>>(),
                "conversation": conversation_metadata,
            }));
        if !self.first.swap(true, Ordering::SeqCst) {
            self.started.notify_one();
            self.release.notified().await;
            // Settle with typed NoBrief, without delivering the parent
            // report that would suppress these later reentries.
            let mut response = StubProvider::new("").complete_turn(request).await?;
            response.blocks = vec![crate::provider::ModelBlock::ToolUse {
                id: "shared-reply-setup-wait".into(),
                name: "WaitFor".into(),
                input: serde_json::json!({
                    "wake": "system",
                    "delivery": "silent",
                    "reason": "leave the parent report pending for peer replies"
                }),
                kind: crate::provider::ModelToolCallKind::Function,
                provider_data: None,
            }];
            response.stop_reason = Some("tool_use".into());
            return Ok(response);
        }
        // The second dispatch is the target: the parent remains gated
        // until all observations exist. Keep its reply route live.
        if !self.target_first.swap(true, Ordering::SeqCst) {
            self.target_started.notify_one();
            self.target_release.notified().await;
        }
        StubProvider::new("done").complete_turn(request).await
    }
}
struct SharedReplyWaiterFixture {
    _home: tempfile::TempDir,
    host: RuntimeHost,
    parent: RuntimeHandle,
    target: RuntimeHandle,
    parent_id: String,
    tasks: Vec<String>,
    provider: Arc<SharedReplyParentGateProvider>,
    setup_brief_ids: std::collections::BTreeSet<String>,
}

impl SharedReplyWaiterFixture {
    fn failure_snapshot(
        provider: &SharedReplyParentGateProvider,
        parent: &RuntimeHandle,
        target: &RuntimeHandle,
    ) -> serde_json::Value {
        let providers = provider
            .observed_requests
            .lock()
            .unwrap()
            .iter()
            .map(|(agent_id, requests)| {
                serde_json::json!({
                    "agent_id": agent_id,
                    "calls": requests.len(),
                    "requests": requests,
                })
            })
            .collect::<Vec<_>>();
        let agents = [parent, target]
            .into_iter()
            .map(|runtime| {
                serde_json::json!({
                    "agent_id": runtime.instance_agent_id(),
                    "turns": runtime.storage().read_recent_turns(8)
                        .map(|turns| turns.into_iter().map(|turn| serde_json::json!({
                            "turn_id": turn.turn_id,
                            "run_id": turn.run_id,
                            "trigger": turn.trigger,
                            "input_message_ids": turn.input_message_ids,
                            "idle_input_batch": turn.idle_input_batch,
                            "live_input_batches": turn.live_input_batches,
                            "terminal": turn.terminal,
                            "runtime_failure": turn.runtime_failure,
                        })).collect::<Vec<_>>())
                        .map_err(|error| error.to_string()),
                })
            })
            .collect::<Vec<_>>();
        serde_json::json!({ "providers": providers, "agents": agents })
    }
}

async fn shared_reply_waiter_fixture() -> SharedReplyWaiterFixture {
    let _home = tempdir().unwrap();
    write_test_model_config(_home.path());
    let mut config = AppConfig::load_with_home(Some(_home.path().to_path_buf())).unwrap();
    config.user_home_dir = Some(_home.path().to_path_buf());
    let provider = Arc::new(SharedReplyParentGateProvider {
        started: Notify::new(),
        release: Notify::new(),
        first: AtomicBool::new(false),
        target_started: Notify::new(),
        target_release: Notify::new(),
        target_first: AtomicBool::new(false),
        observed_requests: Default::default(),
    });
    let host = RuntimeHost::new_with_provider(config, provider.clone()).unwrap();
    host.ensure_default_agent_identity().unwrap();
    let parent = host.default_runtime().await.unwrap();
    let setup_source = parent
        .enqueue(MessageEnvelope::new(
            parent.instance_agent_id(),
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: None,
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: "open the shared reply observation parent".into(),
            },
        ))
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(10), provider.started.notified())
        .await
        .expect("actual parent dispatch must reach the provider");
    let started = parent.agent_state().await.unwrap();
    let parent_turn = started
        .current_turn_id
        .clone()
        .expect("actual Started parent Turn");
    assert_eq!(
        started
            .current_execution_binding
            .as_ref()
            .map(|binding| binding.source_message_id.as_str()),
        Some(setup_source.id.as_str())
    );
    host.create_named_agent("shared-reply-target", None)
        .await
        .unwrap();
    let parent_id = parent
        .agent_summary()
        .await
        .unwrap()
        .identity
        .agent_id
        .clone();
    let mut tasks = Vec::new();
    // The reply body is deduplicated within each batch, but every
    // waiter counts independently toward the P1 limit of eight.
    for index in 0..10 {
        let receipt = parent
            .agent_invocation_service()
            .invoke(InvokeAgentRequest {
                target: InvokeAgentTarget::ExistingAgent {
                    reply_timeout_ms: None,
                    agent_id: "shared-reply-target".into(),
                },
                message: format!("request {index}"),
                authority_class: AuthorityClass::OperatorInstruction,
            })
            .await
            .unwrap();
        let original = host
            .runtime_db()
            .tasks()
            .latest(&receipt.task_handle.task_id)
            .unwrap()
            .expect("actual invocation Task ACK");
        assert_eq!(
            original
                .rejoin_fence()
                .unwrap()
                .source
                .parent_turn_id()
                .unwrap(),
            parent_turn
        );
        tasks.push(receipt.task_handle.task_id);
    }
    assert_eq!(tasks.len(), 10);
    tokio::time::timeout(Duration::from_secs(10), provider.target_started.notified())
        .await
        .expect("the shared reply must originate from a live target execution");
    // A handle loaded before the first invocation may have retired idle.
    // Observe the target instance that now owns the gated execution.
    let target = host.get_public_agent("shared-reply-target").await.unwrap();
    provider.release.notify_one();
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let acked = host
                .runtime_db()
                .queue_entries()
                .latest(&setup_source.id)
                .unwrap()
                .is_some_and(|entry| entry.status == crate::types::QueueEntryStatus::Processed);
            if acked && parent.agent_state().await.unwrap().current_run_id.is_none() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("original parent must finish its actual Queue/Memory ACK");
    let setup_briefs = parent.storage().read_recent_briefs(100).unwrap();
    assert!(
        setup_briefs.is_empty(),
        "setup must not mark the parent report as already delivered"
    );
    let setup_turn = parent
        .storage()
        .read_turn_by_id(&parent_turn)
        .unwrap()
        .unwrap();
    assert!(setup_turn.input_message_ids.contains(&setup_source.id));
    assert!(setup_turn.produced_brief_ids.is_empty());
    assert_eq!(
        setup_turn.terminal.as_ref().unwrap().kind,
        TurnTerminalKind::Completed
    );
    // Only setup needs silent settlement. Explicitly cancel its wait
    // before testing implicit versus explicit reply admission.
    let setup_waits = parent
        .storage()
        .latest_wait_conditions_for_agent(&parent_id)
        .unwrap();
    assert_eq!(setup_waits.len(), 1);
    let setup_wait = &setup_waits[0];
    assert_eq!(setup_wait.status, crate::types::WaitConditionStatus::Active);
    let cleared = parent
        .apply_scheduler_repair(crate::runtime::SchedulerRepairRequest {
            dry_run: false,
            reason: "setup finished; exercise peer reply admission independently".into(),
            operation: crate::runtime::SchedulerRepairOperation::CancelWait {
                wait_id: setup_wait.id.clone(),
                expected_status: setup_wait.status.clone(),
                expected_updated_at: setup_wait.updated_at,
            },
        })
        .await
        .unwrap();
    assert!(cleared.changed);
    let setup_waits = parent
        .storage()
        .latest_wait_conditions_for_agent(&parent_id)
        .unwrap();
    assert_eq!(setup_waits.len(), 1);
    assert_eq!(
        setup_waits[0].status,
        crate::types::WaitConditionStatus::Cancelled,
        "setup wait must not block the remaining settlement batch"
    );
    let setup_brief_ids = setup_briefs
        .iter()
        .map(|brief| brief.id.clone())
        .collect::<std::collections::BTreeSet<_>>();
    SharedReplyWaiterFixture {
        _home,
        host,
        parent,
        target,
        parent_id,
        tasks,
        provider,
        setup_brief_ids,
    }
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn shared_reply_waiter_identities_drain_in_bounded_batches() {
    for use_wait in [false, true] {
        eprintln!("shared-reply phase=fixture_start use_wait={use_wait}");
        let SharedReplyWaiterFixture {
            _home,
            host,
            parent,
            target,
            parent_id,
            tasks,
            provider,
            ..
        } = shared_reply_waiter_fixture().await;
        eprintln!("shared-reply phase=fixture_ready use_wait={use_wait}");
        let registration = if use_wait {
            Some(
                parent
                    .register_wait_for(
                        &parent_id,
                        None,
                        crate::runtime::WaitForWakeKind::TaskResult,
                        Some(tasks[0].clone()),
                        "waiting for peer reply".into(),
                        None,
                    )
                    .await
                    .unwrap(),
            )
        } else {
            None
        };
        let response =
            send_agent_message(&target, &parent_id, "shared-reply", "unique reply body").await;
        provider.target_release.notify_one();
        let reply_id = host
            .runtime_db()
            .agent_message_deliveries()
            .latest(&response.delivery_id)
            .unwrap()
            .unwrap()
            .message_id
            .unwrap();
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                if tasks.iter().all(|id| {
                    parent
                        .storage()
                        .latest_task_record(id)
                        .unwrap()
                        .is_some_and(|task| {
                            matches!(
                                task.status,
                                TaskStatus::Completed | TaskStatus::Failed | TaskStatus::Cancelled
                            )
                        })
                }) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("all concurrent observations should become terminal");
        eprintln!("shared-reply phase=tasks_terminal use_wait={use_wait}");
        let mut signal_ids = Vec::new();
        for id in &tasks {
            let terminal = wait_for_terminal_task(&parent, id).await;
            assert_eq!(terminal.status, TaskStatus::Completed);
            assert_eq!(terminal.detail.as_ref().unwrap()["message_id"], reply_id);
            let signal_id = terminal.parent_message_id.unwrap();
            let signal = parent
                .storage()
                .read_message_by_id(&signal_id)
                .unwrap()
                .unwrap();
            assert_eq!(
                crate::wake_contract::agent_message_reply_reference(&signal),
                Some(reply_id.as_str())
            );
            assert!(!serde_json::to_string(&signal.body)
                .unwrap()
                .contains("unique reply body"));
            assert_eq!(
                parent
                    .task_output(id, false, 0)
                    .await
                    .unwrap()
                    .task
                    .output_preview,
                "unique reply body"
            );
            signal_ids.push(signal_id);
        }
        tokio::time::timeout(Duration::from_secs(45), async {
                loop {
                    let entries = parent.storage().latest_queue_entries().unwrap();
                    if signal_ids
                        .iter()
                        .chain(std::iter::once(&reply_id))
                        .all(|id| {
                            entries.iter().any(|entry| {
                                &entry.message_id == id
                                    && entry.status == crate::types::QueueEntryStatus::Processed
                            })
                        })
                        && signal_ids.iter().all(|id| {
                            host.runtime_db()
                                .task_result_settlements()
                                .latest_for_message(id)
                                .unwrap()
                                .is_some_and(|record| {
                                    record.state
                                        == crate::runtime_db::task_result_settlement::TaskResultSettlementState::Settled
                                })
                        })
                    {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            })
            .await
            .unwrap_or_else(|error| {
                for (task_id, signal_id) in tasks.iter().zip(&signal_ids) {
                    if host
                        .runtime_db()
                        .task_result_settlements()
                        .latest_for_message(signal_id)
                        .unwrap()
                        .is_some()
                    {
                        continue;
                    }
                    let task = parent.storage().latest_task_record(task_id).unwrap();
                    let fence = task.as_ref().map(|task| task.rejoin_fence());
                    let records = host.runtime_db().with_read(|connection| {
                        let mut statement = connection.prepare(
                            "SELECT payload_json FROM task_result_settlements
                             WHERE task_id = ?1 ORDER BY rejoin_generation LIMIT 8",
                        )?;
                        let rows = statement.query_map([task_id], |row| row.get::<_, String>(0))?;
                        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
                    });
                    eprintln!(
                        "missing settlement: signal={signal_id}; task={task:?}; fence={fence:?}; same_task_settlements={records:?}"
                    );
                }
                panic!(
                    "reply and bounded waiter batches must settle: {error}; use_wait={use_wait}; queue={:?}; settlements={:?}; events={:?}",
                    parent.storage().latest_queue_entries(),
                    signal_ids
                        .iter()
                        .map(|id| (
                            id,
                            host.runtime_db()
                                .task_result_settlements()
                                .latest_for_message(id)
                        ))
                        .collect::<Vec<_>>(),
                    parent.storage().read_recent_events(1000).map(|events| {
                        events.into_iter().filter(|event| {
                            matches!(event.kind.as_str(), "runtime_error" | "turn_terminal" | "queue_aborted")
                        }).collect::<Vec<_>>()
                    }),
                )
            });
        eprintln!("shared-reply phase=inputs_settled use_wait={use_wait}");
        let briefs = parent.storage().read_recent_briefs(100).unwrap();
        let batch_limit = crate::runtime::input_consumption::INPUT_BATCH_ITEMS;
        assert_eq!(
            briefs.len(),
            1 + signal_ids
                .len()
                .saturating_sub(batch_limit - 1)
                .div_ceil(batch_limit),
            "one model response per bounded batch, without synthetic task briefs"
        );
        if let Some(registration) = registration {
            let wait = parent
                .storage()
                .latest_wait_conditions_for_agent(&parent_id)
                .unwrap()
                .into_iter()
                .find(|wait| wait.id == registration.condition.id)
                .unwrap();
            assert_eq!(wait.status, crate::types::WaitConditionStatus::Resolved);
            assert_eq!(wait.trigger_message_id(), Some(reply_id.as_str()));
        }
        for signal_id in signal_ids {
            let settlement = host
                .runtime_db()
                .task_result_settlements()
                .latest_for_message(&signal_id)
                .unwrap()
                .expect("reference settlement exists");
            assert_eq!(
                settlement.state,
                crate::runtime_db::task_result_settlement::TaskResultSettlementState::Settled
            );
            assert_eq!(
                settlement.disposition,
                Some(crate::runtime_db::TaskResultSettlementDisposition::ModelDelivered)
            );
        }
    }
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn shared_reply_is_model_delivered_once_beyond_settlement_batch_limit() {
    for use_wait in [false, true] {
        let SharedReplyWaiterFixture {
            _home,
            host,
            parent,
            target,
            parent_id,
            tasks,
            provider,
            setup_brief_ids,
        } = shared_reply_waiter_fixture().await;
        let registration = if use_wait {
            Some(
                parent
                    .register_wait_for(
                        &parent_id,
                        None,
                        crate::runtime::WaitForWakeKind::TaskResult,
                        Some(tasks[0].clone()),
                        "waiting for peer reply".into(),
                        None,
                    )
                    .await
                    .unwrap(),
            )
        } else {
            None
        };
        let response =
            send_agent_message(&target, &parent_id, "shared-reply", "unique reply body").await;
        provider.target_release.notify_one();
        let reply_id = host
            .runtime_db()
            .agent_message_deliveries()
            .latest(&response.delivery_id)
            .unwrap()
            .unwrap()
            .message_id
            .unwrap();
        tokio::time::timeout(Duration::from_secs(30), async {
                loop {
                    if tasks.iter().all(|id| {
                        parent
                            .storage()
                            .latest_task_record(id)
                            .unwrap()
                            .is_some_and(|task| {
                                matches!(
                                    task.status,
                                    TaskStatus::Completed
                                        | TaskStatus::Failed
                                        | TaskStatus::Cancelled
                                )
                            })
                    }) {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            })
            .await
            .unwrap_or_else(|_| {
                panic!(
                    "all concurrent observations should become terminal; use_wait: {use_wait}; snapshot: {:?}",
                    SharedReplyWaiterFixture::failure_snapshot(&provider, &parent, &target),
                )
            });
        let mut signal_ids = Vec::new();
        for id in tasks {
            let terminal = wait_for_terminal_task(&parent, &id).await;
            assert_eq!(terminal.status, TaskStatus::Completed);
            assert_eq!(terminal.detail.as_ref().unwrap()["message_id"], reply_id);
            let signal_id = terminal.parent_message_id.unwrap();
            let signal = parent
                .storage()
                .read_message_by_id(&signal_id)
                .unwrap()
                .unwrap();
            assert_eq!(
                crate::wake_contract::agent_message_reply_reference(&signal),
                Some(reply_id.as_str())
            );
            assert!(!serde_json::to_string(&signal.body)
                .unwrap()
                .contains("unique reply body"));
            assert_eq!(
                parent
                    .task_output(&id, false, 0)
                    .await
                    .unwrap()
                    .task
                    .output_preview,
                "unique reply body"
            );
            signal_ids.push(signal_id);
        }
        let drained = tokio::time::timeout(Duration::from_secs(30), async {
                loop {
                    let entries = parent.storage().latest_queue_entries().unwrap();
                    if signal_ids
                        .iter()
                        .chain(std::iter::once(&reply_id))
                        .all(|id| {
                            entries.iter().any(|entry| {
                                &entry.message_id == id
                                    && entry.status == crate::types::QueueEntryStatus::Processed
                            })
                        })
                        && signal_ids.iter().all(|id| {
                            host.runtime_db()
                                .task_result_settlements()
                                .latest_for_message(id)
                                .unwrap()
                                .is_some_and(|record| {
                                    record.state
                                        == crate::runtime_db::task_result_settlement::TaskResultSettlementState::Settled
                                })
                        })
                        && parent.agent_state().await.unwrap().current_run_id.is_none()
                    {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            })
            .await;
        assert!(
                drained.is_ok(),
                "reply and reference signals must drain; use_wait: {use_wait}; state: {:?}; snapshot: {:?}; settlements: {:?}; briefs: {:?}; queue: {:?}; events: {:?}",
                {
                    let state = parent.agent_state().await.unwrap();
                    serde_json::json!({
                        "current_run_id": state.current_run_id,
                        "current_turn_id": state.current_turn_id,
                        "current_execution_binding": state.current_execution_binding,
                        "last_wake_reason": state.last_wake_reason,
                        "last_turn_terminal": state.last_turn_terminal,
                    })
                },
                SharedReplyWaiterFixture::failure_snapshot(&provider, &parent, &target),
                signal_ids
                    .iter()
                    .map(|id| (
                        id,
                        host.runtime_db()
                            .task_result_settlements()
                            .latest_for_message(id)
                            .unwrap()
                    ))
                    .collect::<Vec<_>>(),
                parent.storage().read_recent_briefs(100).unwrap(),
                parent.storage().latest_queue_entries().unwrap(),
                parent
                    .storage()
                    .read_recent_events(1000)
                    .unwrap()
                    .into_iter()
                    .filter(|event| event.kind == "runtime_error")
                    .collect::<Vec<_>>(),
            );
        let briefs = parent
            .storage()
            .read_recent_briefs(100)
            .unwrap()
            .into_iter()
            .filter(|brief| !setup_brief_ids.contains(&brief.id))
            .collect::<Vec<_>>();
        assert_eq!(
                briefs.len(),
                1 + signal_ids
                    .len()
                    .saturating_sub(crate::runtime_db::task_result_settlement::TASK_RESULT_SETTLEMENT_ADMISSION_LIMIT - 1)
                    .div_ceil(crate::runtime_db::task_result_settlement::TASK_RESULT_SETTLEMENT_ADMISSION_LIMIT),
                "one model response per bounded batch, without synthetic task briefs"
            );
        if let Some(registration) = registration {
            let wait = parent
                .storage()
                .latest_wait_conditions_for_agent(&parent_id)
                .unwrap()
                .into_iter()
                .find(|wait| wait.id == registration.condition.id)
                .unwrap();
            assert_eq!(wait.status, crate::types::WaitConditionStatus::Resolved);
            assert_eq!(wait.trigger_message_id(), Some(reply_id.as_str()));
        }
        for signal_id in signal_ids {
            let settlement = host
                .runtime_db()
                .task_result_settlements()
                .latest_for_message(&signal_id)
                .unwrap()
                .expect("reference settlement exists");
            assert_eq!(
                settlement.state,
                crate::runtime_db::task_result_settlement::TaskResultSettlementState::Settled
            );
            assert_eq!(
                settlement.disposition,
                Some(crate::runtime_db::TaskResultSettlementDisposition::ModelDelivered)
            );
        }
    }
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn failed_existing_agent_delivery_terminates_without_a_target_turn() {
    let (_home, host) = test_host();
    let parent = host.default_runtime().await.unwrap();
    let created = parent
        .agent_invocation_service()
        .invoke(InvokeAgentRequest {
            target: InvokeAgentTarget::NewSubagent {
                template: None,
                name: None,
                workspace_mode: ChildAgentWorkspaceMode::Inherit,
                model_resolution: Some(inherited_model_resolution("openai", "gpt-5.4")),
            },
            message: "bootstrap invocation target".into(),
            authority_class: AuthorityClass::OperatorInstruction,
        })
        .await
        .unwrap();
    let bootstrap = wait_for_terminal_task(&parent, &created.task_handle.task_id).await;
    assert_eq!(bootstrap.status, TaskStatus::Completed);
    let child = host.get_or_create_agent(&created.agent_id).await.unwrap();
    let child_turn_baseline = child.agent_state().await.unwrap().turn_index;
    let parent_agent_id = host.config().default_agent_id.clone();

    let task_id = "task-failed-existing-delivery";
    let prepared = crate::runtime::AgentMessageDeliveryService::prepare(
        AgentMessageSendRequest {
            target_agent_id: created.agent_id.clone(),
            content: MessageBody::Text {
                text: "must fail before execution".into(),
            },
            client_idempotency_key: task_id.into(),
            correlation_id: Some(task_id.into()),
            causation_id: None,
            requested_priority: Some(Priority::Normal),
            forward: false,
            reply_context_id: None,
        },
        AgentMessageCallerContext {
            caller_principal: format!("agent:{parent_agent_id}"),
            caller_agent_id: Some(parent_agent_id),
            principal_kind: AgentMessagePrincipalKind::SupervisingParent,
            route: "supervision_follow_up".into(),
            origin: MessageOrigin::Task {
                task_id: task_id.into(),
            },
            authority_class: AuthorityClass::OperatorInstruction,
            delivery_surface: MessageDeliverySurface::RuntimeSystem,
            admission_context: AdmissionContext::RuntimeOwned,
            current_turn_id: None,
            current_task_id: Some(task_id.into()),
            current_work_item_id: None,
            inherited_routing_context: None,
            routing_activation_id: None,
        },
    )
    .unwrap();
    let now = Utc::now();
    let admitted = host
        .runtime_db()
        .transitions()
        .commit_delivery_admission(
            &crate::runtime_db::transitions::QueueTransitionCommand {
                agent_id: created.agent_id.clone(),
                operation: crate::runtime_db::transitions::QueueOperation::Admit,
                mutation: crate::runtime_db::transitions::QueueMutation::Upsert(
                    crate::types::QueueEntryRecord {
                        message_id: prepared.message.id.clone(),
                        agent_id: created.agent_id.clone(),
                        priority: Priority::Normal,
                        status: QueueEntryStatus::Queued,
                        created_at: now,
                        updated_at: now,
                    },
                ),
                scheduler_claim_work_item: None,
                agent_state: None,
                message_evidence: vec![prepared.message.clone()],
                transcript_entries: Vec::new(),
                turn_record: None,
                audit_events: Vec::new(),
                notify_scheduler: false,
                fault: None,
                brief_evidence: Vec::new(),
            },
            &prepared.record,
        )
        .unwrap()
        .delivery_receipt
        .unwrap();
    let queued = host
        .runtime_db()
        .queue_entries()
        .latest(&prepared.message.id)
        .unwrap()
        .unwrap();
    let mut dropped = queued.clone();
    dropped.status = QueueEntryStatus::Dropped;
    dropped.updated_at = Utc::now();
    host.runtime_db()
        .transitions()
        .commit_queue(&crate::runtime_db::transitions::QueueTransitionCommand {
            agent_id: created.agent_id.clone(),
            operation: crate::runtime_db::transitions::QueueOperation::RepairDrop,
            mutation: crate::runtime_db::transitions::QueueMutation::CompareAndSet {
                expected: queued,
                record: dropped,
            },
            scheduler_claim_work_item: None,
            agent_state: None,
            message_evidence: Vec::new(),
            transcript_entries: Vec::new(),
            turn_record: None,
            audit_events: Vec::new(),
            notify_scheduler: false,
            fault: None,
            brief_evidence: Vec::new(),
        })
        .unwrap();

    let result = host
        .await_invocation_delivery_terminal_result(
            &created.agent_id,
            &admitted.delivery_id,
            task_id,
            false,
        )
        .await
        .unwrap();
    assert_eq!(result.status, TaskStatus::Failed);
    assert!(result.text.contains("queue processing terminated"));
    assert_eq!(
        child.agent_state().await.unwrap().turn_index,
        child_turn_baseline
    );
    let detail = result.task_detail.unwrap();
    assert_eq!(detail["delivery_id"], admitted.delivery_id);
    assert!(detail["activation_id"].is_null());
    assert!(detail["turn_id"].is_null());
}
