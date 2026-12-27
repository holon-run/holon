use super::*;
use crate::{
    provider::{ModelBlock, ModelToolCallKind},
    types::{ToolExecutionRecord, ToolExecutionStatus},
};

// Leave a real, provider-entered operator Turn without a terminal receipt.
async fn interrupted_operator(effect: bool) -> (tempfile::TempDir, RuntimeHost, MessageEnvelope) {
    let (home, host) = canonical_test_host();
    let agent = host.config().default_agent_id.clone();
    let runtime = host.default_runtime().await.unwrap();
    runtime.wait_for_bootstrap().await.unwrap();
    host.shutdown_runtime_recovery_coordinator().await;
    runtime.inject_operator_dispatch_reader_failure(true);
    let request = runtime
        .enqueue(MessageEnvelope::new(
            &agent,
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: None,
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: "original-only request".into(),
            },
        ))
        .await
        .unwrap();
    drop(runtime);
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if host
                .inner
                .runtimes
                .read()
                .await
                .agents
                .get(&agent)
                .is_some_and(|entry| *entry.phase.borrow() == AgentRuntimePhase::Terminated)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let storage = host.agent_storage(&agent).unwrap();
    let mut turn = storage.read_recent_turns(1).unwrap().pop().unwrap();
    assert!(turn.terminal.is_none());
    if effect {
        turn.external_side_effect_possible = true;
        turn.external_side_effect_tool_call_id = Some("uncertain-write".into());
    } else {
        let tool = ToolExecutionRecord {
            id: "tool-saved-read".into(),
            agent_id: agent.clone(),
            work_item_id: None,
            turn_index: turn.turn_index,
            turn_id: Some(turn.turn_id.clone()),
            tool_name: "MockRead".into(),
            created_at: Utc::now(),
            completed_at: Some(Utc::now()),
            duration_ms: 1,
            authority_class: AuthorityClass::OperatorInstruction,
            status: ToolExecutionStatus::Success,
            input: json!({}),
            output: json!({"value": "saved-value-6003"}),
            summary: "completed read".into(),
            call_binding: None,
            invocation_surface: None,
        };
        let db = host.runtime_db();
        let scope = crate::runtime::resident_input_evidence::InputEvidenceScope {
            agent_id: agent.clone(),
            identity_incarnation: db
                .connection()
                .unwrap()
                .query_row(
                    "SELECT identity_incarnation FROM messages WHERE evidence_id=?1",
                    [&request.id],
                    |r| r.get(0),
                )
                .unwrap(),
        };
        db.evidence()
            .append_tool_execution_in_scope(&scope, &tool, &[])
            .unwrap();
        turn.tool_execution_ids.push(tool.id);
    }
    storage.commit_turn_record(&turn).unwrap();
    drop(storage);
    let host = restart_fixture_host(host).await;
    host.recover_startup_dispatch_memory_for_fixture()
        .await
        .unwrap();
    (home, host, request)
}

// The temporary agent memory file stands in for an independently readable
// external receipt. All lookups run through the real MemoryGet tool.
struct ReviewModel {
    round: AtomicU64,
    turn_ref: String,
    source_ref: String,
}

#[async_trait]
impl AgentProvider for ReviewModel {
    async fn complete_turn(&self, request: ProviderTurnRequest) -> Result<ProviderTurnResponse> {
        let input = format!("{:?}", request.conversation);
        let lookup = |id: &str, source: &str| ModelBlock::ToolUse {
            id: id.into(),
            name: "MemoryGet".into(),
            input: json!({"source_ref":source}),
            kind: ModelToolCallKind::Function,
            provider_data: None,
        };
        let block = match self.round.fetch_add(1, Ordering::SeqCst) {
            0 => {
                assert!(input.contains(&self.turn_ref) && input.contains(&self.source_ref));
                assert!(input.contains("Verify uncertain effects"));
                lookup("inspect", &self.turn_ref)
            }
            1 if input.contains("tool_execution:tool-saved-read:output") => {
                lookup("reuse", "tool_execution:tool-saved-read:output")
            }
            1 => lookup("verify", "agent_memory:self"),
            2 => {
                let text = if input.contains("saved-value-6003") {
                    "finished from saved value"
                } else if input.contains("receipt-confirmed") {
                    "write already applied"
                } else {
                    assert!(input.contains("receipt-unavailable"));
                    "cannot verify; please confirm before retry"
                };
                ModelBlock::Text { text: text.into() }
            }
            _ => panic!("unexpected extra review"),
        };
        let mut response = StubProvider::new("unused").complete_turn(request).await?;
        response.blocks = vec![block];
        Ok(response)
    }
}

#[tokio::test]
async fn restart_review_survives_second_restart_without_focus_or_input() {
    for (receipt, expected) in [
        ("", "finished from saved value"),
        ("receipt-confirmed", "write already applied"),
        (
            "receipt-unavailable",
            "cannot verify; please confirm before retry",
        ),
    ] {
        let effect = !receipt.is_empty();
        let (_home, host, request) = Box::pin(interrupted_operator(effect)).await;
        let agent = &request.agent_id;
        let storage = host.agent_storage(agent).unwrap();
        let old = storage.read_recent_turns(1).unwrap().pop().unwrap();
        assert_eq!(
            old.terminal.unwrap().kind,
            crate::types::TurnTerminalKind::Interrupted
        );
        assert!(old.current_work_item_id.is_none());
        let reviews = storage
            .read_recent_messages(10)
            .unwrap()
            .into_iter()
            .filter(MessageEnvelope::is_runtime_owned_internal_followup)
            .collect::<Vec<_>>();
        assert_eq!(reviews.len(), 1, "{:?}", old.trigger);
        let review = &reviews[0];
        assert_eq!(review.authority_class, AuthorityClass::RuntimeInstruction);
        assert_eq!(review.source_refs["source_turn_id"], old.turn_id);
        assert_eq!(review.source_refs["source_message_id"], request.id);
        assert!(
            matches!(&review.body, MessageBody::Text { text } if text.contains("Verify uncertain effects") && !text.contains("original-only request"))
        );
        if effect {
            assert_eq!(
                review.source_refs["uncertain_tool_call_id"],
                "uncertain-write"
            );
        }
        if effect {
            fs::write(storage.data_dir().join("memory/self.md"), receipt).unwrap();
        }
        let model = Arc::new(ReviewModel {
            round: AtomicU64::new(0),
            turn_ref: format!("turn:{}", old.turn_id),
            source_ref: format!("message:{}", request.id),
        });
        drop(storage);
        let config = host.config().as_ref().clone();
        host.shutdown().await.unwrap();
        drop(host);
        let host = RuntimeHost::new_with_provider(config, model.clone()).unwrap();
        host.recover_orphaned_queue_claims_at_startup()
            .await
            .unwrap();
        let storage = host.agent_storage(agent).unwrap();
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let turns = storage.read_recent_turns(10).unwrap();
                if turns.iter().any(|t| {
                    t.turn_id != old.turn_id
                        && t.input_message_ids.contains(&review.id)
                        && t.terminal
                            .as_ref()
                            .is_some_and(|s| s.kind == crate::types::TurnTerminalKind::Completed)
                }) {
                    assert_eq!(turns.len(), 2);
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("review must actually complete in a new turn");
        assert_eq!(model.round.load(Ordering::SeqCst), 3);
        let calls = storage.read_recent_tool_executions(10).unwrap();
        let lookups: Vec<_> = calls
            .iter()
            .filter(|t| t.tool_name == "MemoryGet")
            .map(|t| t.input["source_ref"].as_str().unwrap())
            .collect();
        assert_eq!(calls.len(), if effect { 2 } else { 3 });
        assert_eq!(
            lookups,
            vec![
                model.turn_ref.as_str(),
                if effect {
                    "agent_memory:self"
                } else {
                    "tool_execution:tool-saved-read:output"
                }
            ]
        );
        assert!(storage
            .read_recent_briefs(5)
            .unwrap()
            .iter()
            .any(|b| b.text.contains(expected)));
        assert_eq!(
            storage
                .read_recent_messages(10)
                .unwrap()
                .iter()
                .filter(|m| m.is_runtime_owned_internal_followup())
                .count(),
            1
        );
        let queue = host.runtime_db().queue_entries();
        assert_eq!(
            queue.latest(&request.id).unwrap().unwrap().status,
            if effect {
                QueueEntryStatus::Aborted
            } else {
                QueueEntryStatus::Quarantined
            }
        );
        assert_eq!(
            queue.latest(&review.id).unwrap().unwrap().status,
            QueueEntryStatus::Processed
        );
        host.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn restart_review_interruption_does_not_spawn_another_review() -> Result<()> {
    let (_home, host, request) = Box::pin(interrupted_operator(true)).await;
    let agent = &request.agent_id;
    let storage = host.agent_storage(agent)?;
    let review = storage
        .read_recent_messages(10)?
        .into_iter()
        .find(MessageEnvelope::is_runtime_owned_internal_followup)
        .unwrap();
    let mut turn = storage.read_recent_turns(1)?.pop().unwrap();
    turn.turn_id = "interrupted-review".into();
    turn.run_id = Some("review-run".into());
    turn.turn_index += 1;
    turn.terminal = None;
    turn.trigger = Some(crate::types::TurnTriggerSummary::from_message(&review));
    turn.input_message_ids = vec![review.id.clone()];
    turn.external_side_effect_possible = true;
    host.runtime_db().turn_records().upsert(&turn)?;
    drop(storage);
    let host = restart_fixture_host(host).await;
    host.recover_startup_dispatch_memory_for_fixture().await?;
    assert_eq!(
        host.runtime_db()
            .queue_entries()
            .latest(&review.id)?
            .unwrap()
            .status,
        QueueEntryStatus::Aborted
    );
    assert_eq!(
        host.agent_storage(agent)?
            .read_recent_messages(10)?
            .into_iter()
            .filter(MessageEnvelope::is_runtime_owned_internal_followup)
            .count(),
        1
    );
    host.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn restart_review_rechecks_at_claim_even_after_successful_selection() -> Result<()> {
    use crate::{
        runtime::resident_input_evidence::InputEvidenceScope,
        runtime_db::queue_source::PendingSourceRead,
    };
    let (_home, host, request) = Box::pin(interrupted_operator(true)).await;
    let agent = &request.agent_id;
    let storage = host.agent_storage(agent)?;
    let review = storage
        .read_recent_messages(10)?
        .into_iter()
        .find(MessageEnvelope::is_runtime_owned_internal_followup)
        .unwrap();
    let db = host.runtime_db();
    let scope = InputEvidenceScope {
        agent_id: agent.clone(),
        identity_incarnation: db.connection()?.query_row(
            "SELECT identity_incarnation FROM messages WHERE evidence_id=?1",
            [&review.id],
            |r| r.get(0),
        )?,
    };
    let queue = db.queue_entries().latest(&review.id)?.unwrap();
    let PendingSourceRead::Verified(prepared) = db.selected_pending_source(&scope, &review.id)?
    else {
        panic!("review must initially be eligible");
    };
    db.transaction(|tx| {
        prepared.validate_tx(tx, &scope, &queue)?;
        tx.execute_batch("SAVEPOINT interrupted")?;
        tx.execute(
            "UPDATE agent_states SET status='stopped' WHERE agent_id=?1",
            [agent],
        )?;
        assert!(prepared.validate_tx(tx, &scope, &queue).is_err());
        tx.execute_batch("ROLLBACK TO interrupted")?;
        tx.execute(
            "INSERT INTO current_run_abort_intents VALUES (?1,?2,'original-run',?3,'{}')",
            rusqlite::params![agent, scope.identity_incarnation, request.id],
        )?;
        assert!(prepared.validate_tx(tx, &scope, &queue).is_err());
        tx.execute_batch("ROLLBACK TO interrupted")?;
        // A distinct continuation already took responsibility for that Turn.
        tx.execute(
            "INSERT INTO messages (evidence_id, agent_id, identity_incarnation, message_id,
                                   message_seq, created_at, kind, payload_json, content_hash,
                                   input_evidence_revision)
             SELECT 'other-review', agent_id, identity_incarnation, 'other-review',
                    message_seq+1, created_at, kind, payload_json, content_hash,
                    input_evidence_revision+1
             FROM messages WHERE evidence_id=?1",
            [&review.id],
        )?;
        assert!(prepared.validate_tx(tx, &scope, &queue).is_err());
        tx.execute_batch("ROLLBACK TO interrupted; RELEASE interrupted")?;
        let next = InputEvidenceScope {
            identity_incarnation: scope.identity_incarnation + 1,
            ..scope.clone()
        };
        assert!(prepared.validate_tx(tx, &next, &queue).is_err());
        prepared.validate_tx(tx, &scope, &queue)
    })?;
    let runtime = host.construct_runtime(agent, None, None)?;
    let takeover = runtime
        .enqueue(MessageEnvelope::new(
            agent,
            MessageKind::OperatorPrompt,
            request.origin.clone(),
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: "change the objective instead".into(),
            },
        ))
        .await?;
    db.transaction(|tx| {
        assert!(prepared.validate_tx(tx, &scope, &queue).is_err());
        Ok(())
    })?;
    drop(runtime);
    drop(storage);
    let host = restart_fixture_host(host).await;
    host.recover_orphaned_queue_claims_at_startup().await?;
    let storage = host.agent_storage(agent)?;
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let turns = storage.read_recent_turns(10).unwrap();
            if turns
                .iter()
                .any(|t| t.input_message_ids.contains(&takeover.id) && t.terminal.is_some())
            {
                assert!(turns
                    .iter()
                    .all(|t| !t.input_message_ids.contains(&review.id)));
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await?;
    host.shutdown().await?;
    Ok(())
}
