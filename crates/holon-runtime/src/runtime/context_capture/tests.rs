use super::*;
use crate::runtime::tests::support::{context_config, tempdir, StubProvider};
use std::collections::BTreeMap;

fn fixture() -> (tempfile::TempDir, RuntimeHandle) {
    let home = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "context-capture",
        home.path().to_path_buf(),
        None::<crate::types::WorkspaceEntry>,
        String::new(),
        Arc::new(StubProvider::new("unused")),
        "context-capture".into(),
        context_config(),
    )
    .unwrap();
    let mut config = (*runtime.inner.config_snapshot.load_full()).clone();
    config.user_home_dir = None;
    runtime.inner.config_snapshot.store(Arc::new(config));
    (home, runtime)
}

#[cfg(holon_lib_test_shard = "a")]
#[test]
fn context_work_request_names_focus_and_actual_owner_without_reading_message_hints() {
    let mut state = AgentState::new("context-capture");
    state.current_work_item_id = Some("focused-work".into());
    state.current_execution_binding = Some(crate::types::WorkItemExecutionBinding {
        source_message_id: "actual-input".into(),
        turn_id: "actual-turn".into(),
        work_item_id: Some("actual-owner".into()),
        activation_id: None,
        admission_provenance: None,
        owner: None,
        claimed_work_revision: None,
    });
    let request = context_work_capture_request(&state);
    assert!(request.include_live);
    assert_eq!(
        request.nonopen_limit,
        crate::runtime::resident_work::WORK_NONOPEN_WINDOW
    );
    assert_eq!(
        request.mandatory_roots,
        BTreeSet::from([
            WorkKey::new(WorkFamily::Work, "focused-work"),
            WorkKey::new(WorkFamily::Work, "actual-owner")
        ])
    );
}

#[cfg(holon_lib_test_shard = "a")]
#[test]
fn admission_request_uses_planned_owner_history_without_proposed_execution_roots() {
    let mut state = AgentState::new("context-capture");
    state.current_work_item_id = Some("focused-work".into());
    state.current_execution_binding = Some(crate::types::WorkItemExecutionBinding {
        source_message_id: "actual-input".into(),
        turn_id: "actual-turn".into(),
        work_item_id: Some("actual-owner".into()),
        activation_id: Some("actual-attempt".into()),
        admission_provenance: None,
        owner: None,
        claimed_work_revision: None,
    });
    let mut message = MessageEnvelope::new(
        &state.id,
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "plan a new admission".into(),
        },
    );
    message.turn_id = Some("unpublished-turn".into());
    let request = context_input_evidence_request_for_plan(
        &state,
        Some(&message),
        &context_config(),
        ContextHistoryPreparation {
            work_item_scoped_window: 8,
            window_source: "test",
        },
        BTreeSet::new(),
        4096,
        64 * 1024 * 1024,
        Some(ContextAdmissionPlan {
            work_item_id: Some("planned-owner"),
            token_budget: 8192,
        }),
    )
    .unwrap();
    for (family, id) in [
        (Family::Message, message.id.as_str()),
        (Family::Message, "actual-input"),
        (Family::Turn, "actual-turn"),
        (Family::Attempt, "actual-attempt"),
        (Family::WorkExecution, "actual-owner"),
    ] {
        assert!(request
            .mandatory_roots
            .contains(&InputEvidenceKey::new(family, id)));
    }
    assert!(!request
        .mandatory_roots
        .contains(&InputEvidenceKey::new(Family::Turn, "unpublished-turn")));
    assert!(!request.mandatory_roots.contains(&InputEvidenceKey::new(
        Family::WorkExecution,
        "planned-owner",
    )));
    let owners = request
        .windows
        .iter()
        .filter_map(|window| match &window.selector {
            InputWindowSelector::OwnerTurns { owner } => Some(owner),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        owners,
        vec![&TurnOwner::WorkItem {
            work_item_id: "planned-owner".into(),
        }]
    );
}

#[cfg(holon_lib_test_shard = "a")]
#[tokio::test]
async fn admission_snapshot_keeps_real_publication_and_resources_for_planned_owner() -> Result<()> {
    let (_home, runtime) = fixture();
    let focus = runtime
        .create_work_item(
            "A".into(),
            Some(crate::types::WorkItemPlanStatus::Ready),
            None,
            Vec::new(),
        )
        .await?;
    let owner = runtime
        .create_work_item(
            "B".repeat(96),
            Some(crate::types::WorkItemPlanStatus::Ready),
            None,
            Vec::new(),
        )
        .await?;
    runtime.pick_work_item(focus.id.clone()).await?;
    let message = runtime
        .enqueue(MessageEnvelope::new(
            "context-capture",
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: None,
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: "complete instruction".into(),
            },
        ))
        .await?;
    let before = runtime.agent_state().await?;
    let focused_tokens = runtime
        .prepare_input_admission_tokens(
            &message,
            None,
            ContextAdmissionPlan {
                work_item_id: Some(&focus.id),
                token_budget: usize::MAX,
            },
            None,
        )
        .await?
        .context("admission source missing")?;
    let prepared = runtime
        .prepare_loaded_context_snapshot(
            &message,
            None,
            None,
            false,
            Some(ContextAdmissionPlan {
                work_item_id: Some(&owner.id),
                token_budget: usize::MAX,
            }),
            ContextPreparationRetries::default(),
        )
        .await?;
    let published = runtime.inner.mutation_owner.capture()?.unwrap();
    assert_eq!(prepared.snapshot.agent(), &before);
    assert!(std::ptr::eq(
        prepared.snapshot.agent(),
        published.state.as_ref()
    ));
    assert!(Arc::ptr_eq(
        prepared.snapshot.resident_resources().unwrap(),
        &prepared.material.observation,
    ));
    let owner_tokens = crate::context::input_admission_tokens_from_snapshot(
        &prepared.snapshot,
        prepared.snapshot.prepared_budget(),
    )?;
    assert!(owner_tokens < focused_tokens);
    assert!(crate::context::build_context_from_snapshot(
        &prepared.snapshot,
        prepared.snapshot.prepared_budget(),
    )
    .is_err());
    assert_eq!(runtime.agent_state().await?, before);
    Ok(())
}

#[cfg(holon_lib_test_shard = "a")]
#[test]
fn frozen_trigger_and_work_changes_require_replanning_instead_of_reusing_old_heads() {
    let work = |revision| CapturedWork {
        scope: crate::runtime::resident_input_evidence::InputEvidenceScope {
            agent_id: "context-capture".into(),
            identity_incarnation: 1,
        },
        revision,
        live_complete: true,
        live_work_ids: BTreeSet::new(),
        unresolved_wait_ids: BTreeSet::new(),
        active_frame_ids: BTreeSet::new(),
        turn_wait_keys: BTreeMap::new(),
        task_wait_keys: BTreeMap::new(),
        trigger_wait_keys: BTreeMap::new(),
        nonopen: crate::runtime::resident_work::WorkHistoryCoverage {
            limit: crate::runtime::resident_work::WORK_NONOPEN_WINDOW,
            keys: Vec::new(),
            is_exhaustive: true,
        },
        latest_results: BTreeMap::new(),
        observations: BTreeMap::new(),
        records: Vec::new(),
        budget: None,
    };
    assert!(validate_work_selection(&work(1), &work(2))
        .unwrap_err()
        .downcast_ref::<ContextDependencyChanged>()
        .is_some());
    let trigger = ExternalTriggerRecord {
        external_trigger_id: "trigger".into(),
        target_agent_id: "context-capture".into(),
        scope: ExternalTriggerScope::Agent,
        delivery_mode: CallbackDeliveryMode::EnqueueMessage,
        token: None,
        token_hash: "hash".into(),
        status: ExternalTriggerStatus::Active,
        created_at: Utc::now(),
        revoked_at: None,
        last_delivered_at: None,
        delivery_count: 0,
    };
    let mut changed = trigger.clone();
    changed.delivery_count = 1;
    assert!(validate_trigger_selection(&[trigger.clone()], &[changed])
        .unwrap_err()
        .downcast_ref::<ContextDependencyChanged>()
        .is_some());
    validate_trigger_selection(&[trigger.clone()], &[trigger]).unwrap();
}

#[cfg(holon_lib_test_shard = "a")]
#[test]
fn input_request_preserves_hints_without_adopting_unstarted_turns() {
    let state = AgentState::new("context-capture");
    for kind in [MessageKind::OperatorPrompt, MessageKind::TaskResult] {
        let mut message = MessageEnvelope::new(
            "context-capture",
            kind,
            MessageOrigin::Operator {
                actor_id: None,
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: "accepted before a Turn exists".into(),
            },
        );
        message.turn_id = Some("preallocated-not-started".into());
        message
            .source_refs
            .insert("unvalidated".into(), "turn:arbitrary-body-ref".into());
        let request = context_input_evidence_request(
            &state,
            Some(&message),
            &context_config(),
            ContextHistoryPreparation::default(),
            BTreeSet::new(),
            128,
            1024 * 1024,
        )
        .unwrap();
        assert_eq!(
            request.mandatory_roots,
            BTreeSet::from([InputEvidenceKey::new(Family::Message, &message.id)])
        );
    }
    let request = context_input_evidence_request(
        &state,
        None,
        &context_config(),
        ContextHistoryPreparation::default(),
        BTreeSet::new(),
        128,
        1024 * 1024,
    )
    .unwrap();
    assert!(
        request.mandatory_roots.is_empty(),
        "synthetic preview text is not a durable Message"
    );
}

#[cfg(holon_lib_test_shard = "a")]
#[test]
fn input_request_freezes_current_binding_and_both_history_windows() {
    let mut state = AgentState::new("context-capture");
    state.current_work_item_id = Some("queue-owner-must-not-leak".into());
    state.current_execution_binding = Some(crate::types::WorkItemExecutionBinding {
        activation_id: Some("attempt-original".into()),
        admission_provenance: None,
        claimed_work_revision: None,
        source_message_id: "message-original".into(),
        turn_id: "turn-original".into(),
        work_item_id: Some("execution-owner".into()),
        owner: Some(TurnOwner::WorkItem {
            work_item_id: "execution-owner".into(),
        }),
    });
    let history = ContextHistoryPreparation {
        work_item_scoped_window: 64,
        window_source: "frozen-test-policy",
    };
    let config = context_config();
    let request = context_input_evidence_request(
        &state,
        None,
        &config,
        history,
        BTreeSet::from([InputEvidenceKey::new(
            Family::Message,
            "accepted-queue-root",
        )]),
        512,
        2 * 1024 * 1024,
    )
    .unwrap();
    for (family, id) in [
        (Family::Message, "accepted-queue-root"),
        (Family::Message, "message-original"),
        (Family::Turn, "turn-original"),
        (Family::Attempt, "attempt-original"),
        (Family::WorkExecution, "execution-owner"),
    ] {
        assert!(request
            .mandatory_roots
            .contains(&InputEvidenceKey::new(family, id)));
    }
    assert!(request
        .windows
        .iter()
        .any(|window| window.selector == InputWindowSelector::GlobalTurns
            && window.limit == config.recent_messages + 1));
    assert!(request.windows.iter().any(|window| window.selector
        == InputWindowSelector::OwnerTurns {
            owner: TurnOwner::WorkItem {
                work_item_id: "execution-owner".into()
            }
        }
        && window.limit == 65));
    assert!(!request
        .windows
        .iter()
        .any(|window| matches!(&window.selector,
        InputWindowSelector::OwnerTurns {owner:TurnOwner::WorkItem {work_item_id}}
            if work_item_id=="queue-owner-must-not-leak")));
}

#[cfg(holon_lib_test_shard = "a")]
#[test]
fn input_request_rejects_public_policy_expansion_before_capture() {
    let state = AgentState::new("context-capture");
    for (messages, briefs, owner_window) in [(513, 8, 64), (12, 513, 64), (12, 8, 513)] {
        let mut config = context_config();
        config.recent_messages = messages;
        config.recent_briefs = briefs;
        let history = ContextHistoryPreparation {
            work_item_scoped_window: owner_window,
            ..ContextHistoryPreparation::default()
        };
        let error = context_input_evidence_request(
            &state,
            None,
            &config,
            history,
            BTreeSet::new(),
            1024,
            1024 * 1024,
        )
        .unwrap_err();
        assert!(matches!(
            error.downcast_ref::<InputEvidenceSnapshotError>(),
            Some(InputEvidenceSnapshotError::PolicyOutsideQualification {
                requested: 513,
                maximum: 512
            })
        ));
    }
    let mut config = context_config();
    config.recent_messages = 512;
    let request = context_input_evidence_request(
        &state,
        None,
        &config,
        ContextHistoryPreparation::default(),
        BTreeSet::new(),
        1024,
        1024 * 1024,
    )
    .unwrap();
    assert_eq!(
        request.windows[0].limit, 513,
        "one already-qualified current candidate is distinct from policy expansion"
    );
}

pub(super) fn publish_prompt_history<'a>(
    runtime: &'a RuntimeHandle,
    count: usize,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'a>> {
    Box::pin(async move {
        use crate::runtime::resident_input_evidence::{
            InputEvidenceFamily as Family, InputEvidenceKey as Key,
        };
        use crate::runtime_db::{
            evidence::{
                append_message_tx, committed_brief_tx, insert_brief_evidence_tx,
                upsert_agent_state_tx,
            },
            input_evidence_snapshot::{
                register_committed_input_evidence_tx, validate_existing_input_evidence_tx,
                CanonicalInputEvidence as Fact,
            },
            repositories::{committed_turn_record_tx, upsert_turn_record_tx},
            transitions::{AgentStateMutation, PostCommitEffects, TransitionCommit},
        };
        let mut mutation = runtime.begin_mutation().await.unwrap();
        let expected = mutation.state.clone();
        let created_at = Utc::now();
        let committed = mutation
            .commit_transition(crate::ids::audit_event_id(), |scope| {
                runtime.inner.runtime_db.transaction(|tx| {
                    let mut facts = Vec::new();
                    let mut messages = Vec::new();
                    let mut turns = Vec::new();
                    for index in 0..count {
                        let turn_id = format!("window-history-turn-{index}");
                        let mut message = MessageEnvelope::new(
                            &expected.id,
                            MessageKind::OperatorPrompt,
                            MessageOrigin::Operator {
                                actor_id: None,
                                actor_display_name: None,
                            },
                            AuthorityClass::OperatorInstruction,
                            Priority::Normal,
                            MessageBody::Text {
                                text: format!("history fixture input {index}"),
                            },
                        );
                        message.turn_id = Some(turn_id.clone());
                        message.created_at = created_at + chrono::Duration::seconds(index as i64);
                        let mut brief = BriefRecord::new(
                            &expected.id,
                            crate::types::BriefKind::Result,
                            format!("scheduler-window-sentinel-{index}"),
                            Some(message.id.clone()),
                            None,
                        );
                        brief.turn_id = Some(turn_id.clone());
                        brief.turn_index = Some(index as u64 + 1);
                        brief.created_at = message.created_at;
                        for key in [
                            Key::new(Family::Message, &message.id),
                            Key::new(Family::Brief, &brief.id),
                            Key::new(Family::Turn, &turn_id),
                        ] {
                            validate_existing_input_evidence_tx(tx, scope, &key)?;
                        }
                        let actual_message = append_message_tx(tx, &message)?.0;
                        insert_brief_evidence_tx(tx, &brief)?;
                        let actual_brief = committed_brief_tx(tx, &expected.id, &brief.id)?;
                        let mut turn =
                            crate::types::TurnRecord::new(&expected.id, &turn_id, index as u64 + 1);
                        turn.created_at = actual_message.created_at;
                        turn.input_message_ids = vec![actual_message.id.clone()];
                        turn.trigger = Some(crate::types::TurnTriggerSummary::from_message(
                            &actual_message,
                        ));
                        turn.produced_brief_ids = vec![actual_brief.id.clone()];
                        turn.terminal = Some(crate::types::TurnTerminalSummary {
                            kind: TurnTerminalKind::Completed,
                            reason: None,
                            no_brief_reason: None,
                            completed_at: turn.created_at,
                            duration_ms: 0,
                        });
                        upsert_turn_record_tx(tx, &turn)?;
                        let actual_turn =
                            committed_turn_record_tx(tx, &expected.id, &turn_id)?.record;
                        facts.extend([
                            Fact::Message(actual_message.clone()),
                            Fact::Brief(actual_brief),
                            Fact::Turn(actual_turn.clone()),
                        ]);
                        messages.push(actual_message);
                        turns.push(actual_turn);
                    }
                    let payload: String = tx.query_row(
                        "SELECT payload_json FROM agent_states WHERE agent_id=?1",
                        [&expected.id],
                        |row| row.get(0),
                    )?;
                    let mut state: AgentState = serde_json::from_str(&payload)?;
                    anyhow::ensure!(state == expected, "history fixture State changed");
                    state.turn_index = state.turn_index.max(count as u64);
                    upsert_agent_state_tx(tx, &state)?;
                    let payload: String = tx.query_row(
                        "SELECT payload_json FROM agent_states WHERE agent_id=?1",
                        [&expected.id],
                        |row| row.get(0),
                    )?;
                    let actual_state: AgentState = serde_json::from_str(&payload)?;
                    let input_evidence_delta =
                        register_committed_input_evidence_tx(tx, scope, &facts)?;
                    Ok(TransitionCommit {
                        applied: true,
                        effects: Box::new(PostCommitEffects {
                            agent_state: Some(AgentStateMutation {
                                expected: Some(Box::new(expected.clone())),
                                record: Box::new(actual_state),
                            }),
                            input_evidence_delta,
                            messages,
                            turns,
                            ..Default::default()
                        }),
                        ..Default::default()
                    })
                })
            })
            .await
            .unwrap();
        drop(mutation);
        runtime.apply_transition_commit(committed).await;
    })
}

#[cfg(holon_lib_test_shard = "a")]
#[tokio::test]
async fn named_preparation_preserves_scheduler_briefs_and_prompt_window() {
    let (_home, runtime) = fixture();
    let config = context_config();
    let brief_count = config.recent_briefs + 1;
    assert_eq!(config.recent_messages, config.recent_briefs);
    // Recent Briefs render through their actual Turn; independent Turns
    // keep the oldest result outside both original prompt windows.
    publish_prompt_history(&runtime, brief_count).await;
    let narrow = {
        let mut mutation = runtime.begin_mutation().await.unwrap();
        let (_, record_limit, byte_limit) = mutation.context_input_evidence_policy().unwrap();
        let narrow = InputEvidenceLoadRequest {
            query: None,
            windows: vec![InputWindowRequest {
                selector: InputWindowSelector::RecentBriefs,
                limit: 1,
            }],
            mandatory_roots: Default::default(),
            interrupted_sources: Default::default(),
            selected_completion_brief_ids: Default::default(),
            record_limit,
            byte_limit,
        };
        // A larger Episode request forces real named sidecar preparation;
        // public preparation must also retain the fixed scheduler dependency.
        mutation
            .prepare_owner_input_request(&narrow, config.recent_episode_candidates + 1)
            .await
            .unwrap();
        let inputs = mutation.capture_input_evidence().unwrap();
        assert_eq!(
            inputs
                .window(
                    &InputWindowSelector::RecentBriefs,
                    scheduler::SCHEDULER_BRIEF_LIMIT,
                )
                .unwrap()
                .len(),
            brief_count,
        );
        narrow
    };
    let message = MessageEnvelope::new(
        "context-capture",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "inspect frozen prompt window".into(),
        },
    );
    // Named acquisition must preserve the scheduler dependency without
    // expanding either configured prompt history window.
    let prompt = runtime
        .build_loaded_context_prompt(&message, None, None, false)
        .await
        .unwrap();
    assert!(!prompt
        .rendered_context_attachment
        .contains("scheduler-window-sentinel-0"));
    assert!(prompt
        .rendered_context_attachment
        .contains(&format!("scheduler-window-sentinel-{}", brief_count - 1)));
    let mut mutation = runtime.begin_mutation().await.unwrap();
    let inputs = mutation.capture_input_evidence().unwrap();
    assert_eq!(
        inputs
            .window(
                &InputWindowSelector::RecentBriefs,
                scheduler::SCHEDULER_BRIEF_LIMIT
            )
            .unwrap()
            .len(),
        brief_count,
    );
    drop(inputs);
    // The non-context production wrapper has the same independent policy;
    // it must not shrink the window on a later owner/domain reprepare.
    mutation
        .prepare_owner_input_request(&narrow, config.recent_episode_candidates + 2)
        .await
        .unwrap();
    mutation
        .prepare_owner_inputs(Default::default(), Default::default())
        .await
        .unwrap();
    let inputs = mutation.capture_input_evidence().unwrap();
    assert_eq!(
        inputs
            .window(
                &InputWindowSelector::RecentBriefs,
                scheduler::SCHEDULER_BRIEF_LIMIT
            )
            .unwrap()
            .len(),
        brief_count,
    );
}

#[cfg(holon_lib_test_shard = "a")]
#[tokio::test]
async fn preview_preserves_published_posture_after_unprojected_history_append() {
    let (_home, runtime) = fixture();
    runtime
        .preview_prompt("warm ingress".into(), AuthorityClass::OperatorInstruction)
        .await
        .unwrap();
    let before = runtime.agent_state().await.unwrap();
    runtime
        .storage()
        .append_message(&MessageEnvelope::new(
            "context-capture",
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: None,
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: "fixture history appended outside the State publication".into(),
            },
        ))
        .unwrap();
    assert_eq!(runtime.agent_state().await.unwrap(), before);
    runtime
        .preview_prompt(
            "inspect without changing posture".into(),
            AuthorityClass::OperatorInstruction,
        )
        .await
        .unwrap();
    assert_eq!(runtime.agent_state().await.unwrap(), before);
    assert_eq!(
        runtime
            .inner
            .runtime_db
            .agent_states()
            .latest(&before.id)
            .unwrap()
            .unwrap(),
        before
    );
    runtime.join_owned_mutations().await.unwrap();
}

#[cfg(holon_lib_test_shard = "a")]
#[tokio::test]
async fn configuration_change_during_capture_reacquires_before_returning_prompt() {
    let (_home, runtime) = fixture();
    runtime
        .inner
        .context_capture_checkpoint
        .armed
        .store(true, Ordering::SeqCst);
    let mut preview = tokio::spawn({
        let runtime = runtime.clone();
        async move {
            runtime
                .preview_prompt(
                    "freeze one config version".into(),
                    AuthorityClass::OperatorInstruction,
                )
                .await
        }
    });
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        tokio::select! {
            _ = runtime.inner.context_capture_checkpoint.reached.notified() => {}
            result = &mut preview => match result {
                Ok(Err(error)) => panic!("preview failed before capture checkpoint: {error:#}"),
                Ok(Ok(_)) => panic!("preview returned before capture checkpoint"),
                Err(error) => panic!("preview task failed before capture checkpoint: {error}"),
            }
        }
    })
    .await
    .unwrap();
    let mut replacement = (*runtime.inner.config_snapshot.load_full()).clone();
    replacement.base_context_config.recent_messages = 3;
    runtime.inner.config_snapshot.store(Arc::new(replacement));
    runtime
        .inner
        .context_capture_checkpoint
        .release
        .notify_one();
    let prompt = tokio::time::timeout(std::time::Duration::from_secs(5), preview)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(prompt.frozen_recent_message_limit(), Some(3));
    // A configuration retry reuses the same immutable resource observation.
    assert_eq!(
        prompt
            ._resource_read_material
            .as_ref()
            .unwrap()
            .observation
            .epoch(),
        1
    );
    runtime.join_owned_mutations().await.unwrap();
}

#[cfg(holon_lib_test_shard = "a")]
#[tokio::test]
async fn three_configuration_replacements_preserve_input_for_runtime_rebuild() {
    use crate::provider::{AgentProvider, ProviderTurnRequest, ProviderTurnResponse};
    struct CountingProvider {
        calls: std::sync::atomic::AtomicUsize,
    }
    #[async_trait::async_trait]
    impl AgentProvider for CountingProvider {
        async fn complete_turn(
            &self,
            request: ProviderTurnRequest,
        ) -> Result<ProviderTurnResponse> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            StubProvider::new("recovered after configuration stabilised")
                .complete_turn(request)
                .await
        }
        fn configured_model_refs(&self) -> Vec<String> {
            vec!["stub".into()]
        }
    }
    let home = tempdir().unwrap();
    let provider = Arc::new(CountingProvider {
        calls: std::sync::atomic::AtomicUsize::new(0),
    });
    let runtime = RuntimeHandle::new(
        "context-retry",
        home.path().to_path_buf(),
        None::<crate::types::WorkspaceEntry>,
        String::new(),
        provider.clone(),
        "context-retry".into(),
        context_config(),
    )
    .unwrap();
    let mut config = (*runtime.inner.config_snapshot.load_full()).clone();
    config.user_home_dir = None;
    runtime.inner.config_snapshot.store(Arc::new(config));
    let accepted = runtime
        .enqueue(MessageEnvelope::new(
            "context-retry",
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: None,
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Next,
            MessageBody::Text {
                text: "retain this accepted input across configuration churn".into(),
            },
        ))
        .await
        .unwrap();
    runtime
        .inner
        .context_capture_checkpoint
        .armed
        .store(true, Ordering::SeqCst);
    let mut loop_task = tokio::spawn(runtime.clone().run());
    for attempt in 0..3 {
        tokio::time::timeout(
            std::time::Duration::from_secs(10),
            runtime.inner.context_capture_checkpoint.reached.notified(),
        )
        .await
        .unwrap();
        let mut replacement = (*runtime.inner.config_snapshot.load_full()).clone();
        replacement.base_context_config.recent_messages = attempt + 3;
        runtime.inner.config_snapshot.store(Arc::new(replacement));
        assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
        if attempt < 2 {
            runtime
                .inner
                .context_capture_checkpoint
                .armed
                .store(true, Ordering::SeqCst);
        }
        runtime
            .inner
            .context_capture_checkpoint
            .release
            .notify_one();
    }
    tokio::time::timeout(std::time::Duration::from_secs(15), async {
        loop {
            if runtime
                .inner
                .runtime_db
                .queue_entries()
                .latest(&accepted.id)
                .unwrap()
                .is_some_and(|entry| entry.status == QueueEntryStatus::Interrupted)
            {
                break;
            }
            if loop_task.is_finished() {
                panic!(
                    "run loop failed before preserving accepted input: {:?}",
                    (&mut loop_task).await
                );
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let events = runtime.storage().read_recent_events(2000).unwrap();
    assert!(events
        .iter()
        .any(|event| event.kind == "queue_entry_settled"
            && event.data["message_id"].as_str() == Some(accepted.id.as_str())
            && event.data["status"].as_str() == Some("interrupted")
            && event.data["reason"].as_str() == Some("context_preparation_retry_exhausted")));
    assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
    assert!(events.iter().all(|event| event.kind != "turn_started"));
    assert!(runtime
        .inner
        .runtime_db
        .transitions()
        .load_execution_protocol_state_if_initialized("context-retry")
        .unwrap()
        .is_none_or(|execution| execution.attempts.values().all(|attempt| {
            attempt.source_message_id.as_deref() != Some(accepted.id.as_str())
        })));
    let persisted = runtime
        .storage()
        .read_message_by_id(&accepted.id)
        .unwrap()
        .unwrap();
    assert_eq!(persisted.body, accepted.body);
    assert_eq!(persisted.authority_class, accepted.authority_class);
    let stable_config = runtime
        .inner
        .config_snapshot
        .load()
        .base_context_config
        .clone();
    runtime.request_service_shutdown().await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(10), loop_task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    runtime.join_owned_mutations().await.unwrap();
    drop(runtime);

    // Interrupted inputs re-enter through the existing bootstrap recovery
    // boundary; context acquisition does not add a background retry loop.
    let runtime = RuntimeHandle::new(
        "context-retry",
        home.path().to_path_buf(),
        None::<crate::types::WorkspaceEntry>,
        String::new(),
        provider.clone(),
        "context-retry".into(),
        stable_config,
    )
    .unwrap();
    let mut config = (*runtime.inner.config_snapshot.load_full()).clone();
    config.user_home_dir = None;
    runtime.inner.config_snapshot.store(Arc::new(config));
    let loop_task = tokio::spawn(runtime.clone().run());
    tokio::time::timeout(std::time::Duration::from_secs(15), async {
        loop {
            if runtime
                .inner
                .runtime_db
                .queue_entries()
                .latest(&accepted.id)
                .unwrap()
                .is_some_and(|entry| entry.status == QueueEntryStatus::Processed)
            {
                break;
            }
            assert!(
                !loop_task.is_finished(),
                "restarted run loop failed before recovery"
            );
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
    let recovered_input = runtime
        .storage()
        .read_message_by_id(&accepted.id)
        .unwrap()
        .unwrap();
    assert_eq!(recovered_input.body, accepted.body);
    assert_eq!(recovered_input.authority_class, accepted.authority_class);
    runtime.request_service_shutdown().await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(10), loop_task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    runtime.join_owned_mutations().await.unwrap();
}

#[cfg(holon_lib_test_shard = "a")]
#[test]
fn exhausted_context_retry_preserves_accepted_input_for_recovery() {
    let error = anyhow::Error::new(ContextPreparationRetryExhausted).context(
        crate::runtime_error::RuntimeError::new(
            crate::runtime_error::RuntimeErrorDomain::Conflict,
            "context_preparation_retry_exhausted",
            "Context preparation is waiting for a stable configuration",
        )
        .with_retryable(true),
    );
    assert!(crate::runtime_error::describe_runtime_error(&error).retryable);
    for kind in [MessageKind::OperatorPrompt, MessageKind::TaskResult] {
        assert_eq!(
            super::super::runtime_error_queue_settlement(&kind, false, &error),
            (
                QueueEntryStatus::Interrupted,
                "context_preparation_retry_exhausted"
            )
        );
    }
}

#[cfg(holon_lib_test_shard = "a")]
#[tokio::test]
async fn input_evidence_preparation_write_failure_surfaces_root_cause_in_context_capture(
) -> Result<()> {
    let (_home, runtime) = fixture();
    runtime.await_initial_resources().await;

    let scope = crate::runtime::resident_input_evidence::InputEvidenceScope {
        agent_id: "context-capture".into(),
        identity_incarnation: runtime.inner.identity_incarnation,
    };

    // Prepare once so episodes, work, tasks, and scheduling are resident, then
    // explicitly unprepare only the resident input domain to test read-side errors.
    {
        let mut mutation = runtime.begin_mutation().await?;
        mutation
            .prepare_owner_inputs(Default::default(), Default::default())
            .await?;
        mutation.unprepare_input_evidence_fixture().await?;
    }

    let message = runtime
        .enqueue(MessageEnvelope::new(
            &scope.agent_id,
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: None,
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: "check input evidence error reporting".into(),
            },
        ))
        .await?;
    {
        let mut mutation = runtime.begin_mutation().await?;
        mutation.unprepare_input_evidence_fixture().await?;
    }

    // 1. Direct resident domain capture (no prior failure recorded) reports
    //    NotPreparedYet with agent/scope identifiers and retryable Interrupted
    //    settlement, while Stage 6 single-layer `capture_ready_turn_context`
    //    succeeds directly from SQLite + `VersionedEvidenceCache` without
    //    needing `AgentSnapshot.input_evidence`.
    let not_prepared_err = {
        let mutation = runtime.begin_mutation().await?;
        mutation
            .capture_input_evidence()
            .expect_err("unprepared resident input domain must report NotPreparedYet")
    };
    assert!(
        matches!(
            not_prepared_err.downcast_ref::<InputEvidenceSnapshotError>(),
            Some(InputEvidenceSnapshotError::NotPreparedYet { .. })
        ),
        "expected NotPreparedYet, got: {not_prepared_err:#}"
    );
    let not_prepared_msg = not_prepared_err.to_string();
    assert!(
        not_prepared_msg.contains("agent=context-capture")
            && not_prepared_msg
                .contains(&format!("scope=incarnation:{}", scope.identity_incarnation))
            && not_prepared_msg.contains("not yet prepared"),
        "unexpected NotPreparedYet message: {not_prepared_msg}"
    );
    assert!(
        !not_prepared_msg.contains("has not been prepared"),
        "bare legacy wording must not appear: {not_prepared_msg}"
    );
    let not_prepared_desc = crate::runtime_error::describe_runtime_error(&not_prepared_err);
    assert!(not_prepared_desc.retryable);
    assert_eq!(not_prepared_desc.code, "input_evidence_not_prepared");
    assert_eq!(
        super::super::runtime_error_queue_settlement(
            &MessageKind::OperatorPrompt,
            false,
            &not_prepared_err,
        ),
        (QueueEntryStatus::Interrupted, "input_evidence_not_prepared")
    );
    let admission_plan = ContextAdmissionPlan {
        work_item_id: None,
        token_budget: context_config().prompt_budget_estimated_tokens,
    };
    runtime
        .capture_ready_turn_context(&message, None, None, Some(admission_plan), None)
        .await
        .expect("Stage 6 single-layer Admission capture succeeds without resident input_evidence");

    // 2. Inject a real SQLite storage write failure on `audit_events` so
    //    `runtime_db.prepared_input.audit` fails across multiple attempts.
    runtime.inner.runtime_db.transaction(|tx| {
        tx.execute_batch(
            "CREATE TRIGGER fail_audit_insert_for_test
             BEFORE INSERT ON audit_events
             BEGIN
                 SELECT RAISE(ABORT, 'injected audit storage failure');
             END;",
        )?;
        Ok(())
    })?;

    for idx in 0..3 {
        let mut mutation = runtime.begin_mutation().await?;
        let write_err = mutation
            .append_original_audit_event(AuditEvent::legacy(
                format!("failing_audit_{idx}"),
                serde_json::json!({}),
            ))
            .await
            .expect_err("audit write trigger must fail prepared_input.audit");
        assert!(
            format!("{write_err:#}").contains("injected audit storage failure"),
            "unexpected write failure: {write_err:#}"
        );
    }

    // Subsequent context capture and direct mutation capture must report the
    // recorded write failure cause, SQLite error code, attempts, timestamp, and
    // owning agent/scope identifiers instead of "has not been prepared".
    let capture_err = runtime
        .capture_ready_turn_context(&message, None, None, None, None)
        .await
        .err()
        .expect("context capture after audit write failure must fail");
    assert!(
        matches!(
            capture_err.downcast_ref::<InputEvidenceSnapshotError>(),
            Some(InputEvidenceSnapshotError::PreparationFailed { .. })
        ),
        "expected PreparationFailed, got: {capture_err:#}"
    );
    let rendered = capture_err.to_string();
    assert!(
        rendered.contains("input evidence preparation failed for agent=context-capture")
            && rendered.contains(&format!("scope=incarnation:{}", scope.identity_incarnation))
            && rendered.contains("storage write error")
            && rendered.contains("sqlite code 19")
            && rendered.contains("injected audit storage failure")
            && rendered.contains("op=runtime_db.prepared_input.audit")
            && rendered.contains("attempts=3")
            && rendered.contains("last at "),
        "context capture error missing root cause or identifiers: {rendered}"
    );
    assert!(
        !rendered.contains("has not been prepared"),
        "context capture must not return bare unprepared wording: {rendered}"
    );

    {
        let mutation = runtime.begin_mutation().await?;
        let direct_err = mutation
            .capture_input_evidence()
            .expect_err("mutation capture must also carry recorded failure");
        assert!(
            direct_err
                .to_string()
                .contains("injected audit storage failure")
                && direct_err.to_string().contains("agent=context-capture")
                && direct_err.to_string().contains("attempts=3"),
            "direct capture error missing failure detail: {direct_err}"
        );
    }

    // 3. Verify environmental SQLITE_FULL (code 13) classification avoids
    //    settling as a non-retryable terminal `runtime_error`.
    runtime
        .inner
        .runtime_db
        .clear_input_preparation_failure(&scope);
    let sqlite_full = anyhow::Error::new(rusqlite::Error::SqliteFailure(
        rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_FULL),
        Some("database or disk is full".into()),
    ));
    let full_failure =
        crate::runtime_db::input_evidence_snapshot::InputPreparationFailure::from_storage_write_error(
            &sqlite_full,
            Some("runtime_db.prepared_input.audit"),
            Utc::now(),
        )
        .expect("SQLITE_FULL captured");
    runtime
        .inner
        .runtime_db
        .record_input_preparation_failure(&scope, full_failure);
    let full_capture_err = runtime
        .capture_ready_turn_context(&message, None, None, None, None)
        .await
        .err()
        .expect("context capture must surface SQLITE_FULL cause");
    let full_rendered = full_capture_err.to_string();
    assert!(
        full_rendered.contains("sqlite code 13: database or disk is full")
            && full_rendered.contains("agent=context-capture")
            && full_rendered.contains(&format!("scope=incarnation:{}", scope.identity_incarnation)),
        "SQLITE_FULL context capture message missing details: {full_rendered}"
    );
    let full_desc = crate::runtime_error::describe_runtime_error(&full_capture_err);
    assert_eq!(
        full_desc.domain,
        crate::runtime_error::RuntimeErrorDomain::Storage
    );
    assert_eq!(full_desc.code, "input_evidence_preparation_failed");
    assert!(full_desc.retryable);
    assert_eq!(
        full_desc
            .safe_context
            .get("sqlite_code")
            .map(String::as_str),
        Some("13")
    );
    assert_eq!(
        super::super::runtime_error_queue_settlement(
            &MessageKind::OperatorPrompt,
            false,
            &full_capture_err,
        ),
        (
            QueueEntryStatus::Interrupted,
            "input_evidence_preparation_failed"
        )
    );

    // 4. Removing the trigger and preparing inputs clears the recorded failure.
    runtime.inner.runtime_db.transaction(|tx| {
        tx.execute_batch("DROP TRIGGER fail_audit_insert_for_test;")?;
        Ok(())
    })?;
    {
        let mut mutation = runtime.begin_mutation().await?;
        mutation
            .prepare_owner_inputs(Default::default(), Default::default())
            .await?;
        assert!(
            runtime
                .inner
                .runtime_db
                .last_input_preparation_failure(&scope)
                .is_none(),
            "successful preparation must clear recorded failure"
        );
        mutation.unprepare_input_evidence_fixture().await?;
    }
    let after_recovery_err = {
        let mutation = runtime.begin_mutation().await?;
        mutation
            .capture_input_evidence()
            .expect_err("unprepared resident domain after recovery should report NotPreparedYet")
    };
    assert!(
        matches!(
            after_recovery_err.downcast_ref::<InputEvidenceSnapshotError>(),
            Some(InputEvidenceSnapshotError::NotPreparedYet { .. })
        ),
        "stale failure leaked after recovery: {after_recovery_err:#}"
    );
    runtime
        .capture_ready_turn_context(&message, None, None, Some(admission_plan), None)
        .await
        .expect("single-layer context capture recovers once recorded storage write failure clears");

    Ok(())
}
