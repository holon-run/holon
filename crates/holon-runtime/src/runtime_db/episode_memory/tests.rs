use super::*;
use crate::{
    memory::episode_transition::{
        plan_episode_memory, EpisodeMemoryPlanInput, FrozenEpisodeMemoryValues,
    },
    types::{
        AgentKind, AgentOwnership, AgentProfilePreset, AgentStatus, AgentVisibility,
        AuthorityClass, ClosureDecision, ClosureOutcome, MessageBody, MessageEnvelope, MessageKind,
        MessageOrigin, Priority, RuntimePosture, WaitingReason, WorkingMemorySnapshot,
    },
};

struct Fixture {
    _directory: tempfile::TempDir,
    db: RuntimeDb,
    state: AgentState,
    message: MessageEnvelope,
    timestamp: DateTime<Utc>,
}

impl Fixture {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let db = RuntimeDb::open_and_migrate(
            directory.path().join("runtime.sqlite"),
            directory.path().join("runtime.lock"),
        )
        .unwrap();
        let timestamp = "2026-10-12T00:00:00Z".parse().unwrap();
        let identity = AgentIdentityRecord::new(
            "agent-a",
            AgentKind::Named,
            AgentVisibility::Public,
            AgentOwnership::SelfOwned,
            AgentProfilePreset::PublicNamed,
            None,
            None,
        );
        db.agent_identities().upsert(&identity).unwrap();
        let mut state = AgentState::new("agent-a");
        state.status = AgentStatus::AwakeIdle;
        state.turn_index = 1;
        state.current_turn_id = Some("turn-1".into());
        let mut message = MessageEnvelope::new(
            "agent-a",
            MessageKind::InternalFollowup,
            MessageOrigin::System {
                subsystem: "episode-test".into(),
            },
            AuthorityClass::RuntimeInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: "continue".into(),
            },
        );
        message.id = "message-1".into();
        let mut turn = TurnRecord::new(&state.id, "turn-1", 1);
        turn.created_at = timestamp;
        turn.input_message_ids.push(message.id.clone());
        // Started turns are valid episode sources; terminal is deliberately None.
        db.turn_records().upsert(&turn).unwrap();
        db.agent_states().upsert_for_fixture(&state).unwrap();
        Self {
            _directory: directory,
            db,
            state,
            message,
            timestamp,
        }
    }

    fn command(&self, finalize: bool) -> EpisodeMemoryTransitionCommand {
        let snapshot = if finalize {
            WorkingMemorySnapshot {
                objective: Some("finish objective".into()),
                work_summary: Some("progress".into()),
                ..Default::default()
            }
        } else {
            WorkingMemorySnapshot::default()
        };
        let prior = closure(false);
        let current = closure(finalize);
        let frozen = FrozenEpisodeMemoryValues {
            timestamp: self.timestamp,
            initial_builder_id: "episode-1".into(),
            fallback_builder_id: "episode-fallback".into(),
            next_builder_id: "episode-2".into(),
            audit_event_id: "episode-audit-1".into(),
        };
        let plan = plan_episode_memory(
            EpisodeMemoryPlanInput {
                agent: &self.state,
                actual_dispatch_turn_id: "turn-1",
                trigger: &self.message,
                prior_closure: &prior,
                current_closure: &current,
                previous_snapshot: &snapshot,
                current_snapshot: &snapshot,
            },
            &frozen,
        );
        self.command_from_plan(plan)
    }

    fn command_from_plan(&self, plan: EpisodeMemoryPlan) -> EpisodeMemoryTransitionCommand {
        EpisodeMemoryTransitionCommand::new(
            EpisodeMemoryKey {
                agent_id: self.state.id.clone(),
                identity_incarnation: 1,
                actual_dispatch_turn_id: "turn-1".into(),
            },
            EpisodeMemoryInvocation {
                message_id: self.message.id.clone(),
                turn_index: 1,
            },
            self.state.clone(),
            plan,
            self.timestamp,
        )
        .unwrap()
    }

    fn count(&self, table: &str) -> i64 {
        self.db
            .connection()
            .unwrap()
            .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                row.get(0)
            })
            .unwrap()
    }

    fn durable_state(&self) -> AgentState {
        self.db
            .agent_states()
            .latest(&self.state.id)
            .unwrap()
            .unwrap()
    }

    fn revision(&self) -> i64 {
        self.db
            .connection()
            .unwrap()
            .query_row(
                "SELECT control_revision FROM agent_states WHERE agent_id = 'agent-a'",
                [],
                |row| row.get(0),
            )
            .unwrap()
    }

    fn sequences(&self) -> Vec<(String, String, i64)> {
        let connection = self.db.connection().unwrap();
        let mut statement = connection.prepare("SELECT domain, scope_key, last_value FROM runtime_sequences ORDER BY domain, scope_key").unwrap();
        let rows = statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .unwrap();
        rows.collect::<rusqlite::Result<Vec<_>>>().unwrap()
    }
}

fn closure(waiting: bool) -> ClosureDecision {
    ClosureDecision {
        outcome: if waiting {
            ClosureOutcome::Waiting
        } else {
            ClosureOutcome::Completed
        },
        waiting_reason: waiting.then_some(WaitingReason::AwaitingOperatorInput),
        work_signal: None,
        runtime_posture: if waiting {
            RuntimePosture::Sleeping
        } else {
            RuntimePosture::Awake
        },
        evidence: Vec::new(),
    }
}

fn embedded_business_state_tx(fixture: &Fixture, tx: &Transaction<'_>) -> AgentState {
    let work = crate::types::WorkItemRecord::new(
        &fixture.state.id,
        "actual final business owner",
        crate::types::WorkItemState::Open,
    );
    super::super::repositories::insert_new_work_item_tx(tx, &work).unwrap();
    let mut state = fixture.state.clone();
    state.status = AgentStatus::Stopped;
    state.current_run_id = None;
    state.current_turn_id = None;
    state.current_work_item_id = Some(work.id);
    state.total_input_tokens = 11;
    state.total_output_tokens = 13;
    state.last_wake_reason = Some("actual compound settlement".into());
    upsert_agent_state_at_tx(tx, &state, fixture.timestamp).unwrap();
    state
}

fn embedded_command(
    fixture: &Fixture,
    final_business_state: &AgentState,
) -> EpisodeMemoryTransitionCommand {
    let snapshot = WorkingMemorySnapshot {
        current_work_item_id: final_business_state.current_work_item_id.clone(),
        objective: Some("actual compound final memory".into()),
        work_summary: Some("complete original dispatch".into()),
        ..Default::default()
    };
    let mut refreshed = final_business_state.clone();
    refreshed.working_memory.current_working_memory = snapshot.clone();
    let frozen = FrozenEpisodeMemoryValues {
        timestamp: fixture.timestamp,
        initial_builder_id: "episode-embedded".into(),
        fallback_builder_id: "episode-embedded-fallback".into(),
        next_builder_id: "episode-embedded-next".into(),
        audit_event_id: "episode-embedded-audit".into(),
    };
    let plan = plan_episode_memory(
        EpisodeMemoryPlanInput {
            agent: &refreshed,
            actual_dispatch_turn_id: "turn-1",
            trigger: &fixture.message,
            prior_closure: &closure(false),
            current_closure: &closure(true),
            previous_snapshot: &snapshot,
            current_snapshot: &snapshot,
        },
        &frozen,
    );
    fixture.command_from_plan(plan)
}

#[test]
fn embedded_memory_preserves_actual_final_business_state_and_final_control_revision() {
    let fixture = Fixture::new();
    let template = fixture.command(false);
    let receipt = fixture
        .db
        .transaction(|tx| {
            let validated = prepare_embedded_episode_memory_tx(
                tx,
                template.key(),
                template.invocation(),
                &fixture.state,
            )?;
            let final_business = embedded_business_state_tx(&fixture, tx);
            let command = embedded_command(&fixture, &final_business);
            let EpisodeMemoryCommit::Applied {
                receipt,
                transition,
                ..
            } = write_embedded_episode_memory_tx(validated, &command, &final_business, None)?
            else {
                panic!("a new embedded phase must commit")
            };
            let stored = state_tx(tx, &fixture.state.id)?.unwrap();
            let mut non_memory = stored.clone();
            non_memory.working_memory = fixture.state.working_memory.clone();
            assert_eq!(non_memory, final_business);
            assert_eq!(stored, *command.candidate());
            assert!(stored
                .working_memory
                .active_episode_builder
                .as_ref()
                .unwrap()
                .latest_message_count
                .is_none());
            assert_eq!(
                transition.effects.agent_state.unwrap().record.as_ref(),
                &stored
            );
            let revision: i64 = tx.query_row(
                "SELECT control_revision FROM agent_states WHERE agent_id=?1",
                [&fixture.state.id],
                |row| row.get(0),
            )?;
            assert_eq!(receipt.agent_control_revision, revision as u64);
            Ok(receipt)
        })
        .unwrap();
    assert_eq!(fixture.revision() as u64, receipt.agent_control_revision);
    assert_eq!(fixture.count("episode_memory_results"), 1);
    assert_eq!(fixture.count("context_episode_anchors"), 1);
}

#[test]
fn embedded_memory_rejects_stale_non_memory_plan_and_rolls_back_business_writes() {
    for stale in ["focus", "pending", "posture", "turn"] {
        let fixture = Fixture::new();
        let template = fixture.command(false);
        let error = fixture
            .db
            .transaction(|tx| {
                let validated = prepare_embedded_episode_memory_tx(
                    tx,
                    template.key(),
                    template.invocation(),
                    &fixture.state,
                )?;
                let final_business = embedded_business_state_tx(&fixture, tx);
                let mut command = embedded_command(&fixture, &final_business);
                match stale {
                    "focus" => command.plan.candidate.current_work_item_id = None,
                    "pending" => command.plan.candidate.pending += 1,
                    "posture" => command.plan.candidate.status = AgentStatus::AwakeIdle,
                    "turn" => command.plan.candidate.turn_index += 1,
                    _ => unreachable!(),
                }
                write_embedded_episode_memory_tx(validated, &command, &final_business, None)
            })
            .unwrap_err();
        assert!(error.to_string().contains("non-memory business field"));
        assert_eq!(fixture.durable_state(), fixture.state);
        for table in [
            "work_items",
            "context_episode_anchors",
            "audit_events",
            "runtime_index_outbox",
            "episode_memory_results",
        ] {
            assert_eq!(fixture.count(table), 0, "{stale}: {table}");
        }
    }
}

#[test]
fn embedded_memory_rejects_changed_memory_baseline_and_inexact_final_readback() {
    for invalid in ["baseline", "readback"] {
        let fixture = Fixture::new();
        let template = fixture.command(false);
        let error = fixture
            .db
            .transaction(|tx| {
                let validated = prepare_embedded_episode_memory_tx(
                    tx,
                    template.key(),
                    template.invocation(),
                    &fixture.state,
                )?;
                let mut final_business = embedded_business_state_tx(&fixture, tx);
                if invalid == "baseline" {
                    final_business.working_memory.compression_epoch += 1;
                    upsert_agent_state_at_tx(tx, &final_business, fixture.timestamp)?;
                } else {
                    final_business.pending += 1;
                }
                let command = embedded_command(&fixture, &final_business);
                write_embedded_episode_memory_tx(validated, &command, &final_business, None)
            })
            .unwrap_err();
        assert!(error.to_string().contains(if invalid == "baseline" {
            "changed the memory baseline"
        } else {
            "was not read back exactly"
        }));
        assert_eq!(fixture.durable_state(), fixture.state);
        assert_eq!(fixture.count("work_items"), 0);
        assert_eq!(fixture.count("episode_memory_results"), 0);
    }
}

#[test]
fn embedded_memory_phase_collision_precedes_state_occ_and_never_acknowledges_outer_work() {
    let fixture = Fixture::new();
    let command = fixture.command(true);
    fixture.db.commit_episode_memory(&command).unwrap();
    let durable = fixture.durable_state();
    let error = fixture
        .db
        .transaction(|tx| {
            let _validated = prepare_embedded_episode_memory_tx(
                tx,
                command.key(),
                command.invocation(),
                &fixture.state,
            )?;
            panic!("an existing inner phase cannot skip the outer command receipt");
            #[allow(unreachable_code)]
            Ok(())
        })
        .unwrap_err();
    assert_eq!(
        error.downcast_ref::<EpisodeMemoryError>(),
        Some(&EpisodeMemoryError::EmbeddedPhaseCollision)
    );
    assert_eq!(fixture.durable_state(), durable);
    assert_eq!(fixture.count("episode_memory_results"), 1);
}

#[test]
fn embedded_memory_rechecks_final_dispatch_ownership_and_identity() {
    for changed in ["source", "identity"] {
        let fixture = Fixture::new();
        let template = fixture.command(false);
        let error = fixture
            .db
            .transaction(|tx| {
                let validated = prepare_embedded_episode_memory_tx(
                    tx,
                    template.key(),
                    template.invocation(),
                    &fixture.state,
                )?;
                let final_business = embedded_business_state_tx(&fixture, tx);
                if changed == "source" {
                    let mut turn = turn_tx(tx, "turn-1")?.unwrap();
                    turn.input_message_ids.clear();
                    tx.execute(
                        "UPDATE turn_records SET payload_json=?1 WHERE turn_id='turn-1'",
                        [serde_json::to_string(&turn)?],
                    )?;
                } else {
                    let payload: String = tx.query_row(
                        "SELECT payload_json FROM agent_identities WHERE agent_id=?1",
                        [&fixture.state.id],
                        |row| row.get(0),
                    )?;
                    let mut identity: AgentIdentityRecord = serde_json::from_str(&payload)?;
                    identity.status = AgentRegistryStatus::Deleting;
                    super::super::evidence::upsert_agent_identity_tx(tx, &identity)?;
                }
                let command = embedded_command(&fixture, &final_business);
                write_embedded_episode_memory_tx(validated, &command, &final_business, None)
            })
            .unwrap_err();
        assert!(error.to_string().contains(if changed == "source" {
            "does not own its invocation message"
        } else {
            "incarnation is no longer active"
        }));
        assert_eq!(fixture.durable_state(), fixture.state);
        assert_eq!(fixture.count("work_items"), 0);
        assert_eq!(fixture.count("episode_memory_results"), 0);
    }
}

#[test]
fn embedded_memory_fault_rolls_back_outer_work_state_and_every_memory_write() {
    for point in [
        EpisodeMemoryFaultPoint::AfterValidation,
        EpisodeMemoryFaultPoint::AfterEpisodeWrite,
        EpisodeMemoryFaultPoint::AfterStateWrite,
        EpisodeMemoryFaultPoint::AfterAuditWrites,
        EpisodeMemoryFaultPoint::AfterIndexWrites,
        EpisodeMemoryFaultPoint::AfterReceiptWrite,
    ] {
        let fixture = Fixture::new();
        let template = fixture.command(false);
        let before_revision = fixture.revision();
        assert!(fixture
            .db
            .transaction(|tx| {
                let validated = prepare_embedded_episode_memory_tx(
                    tx,
                    template.key(),
                    template.invocation(),
                    &fixture.state,
                )?;
                let final_business = embedded_business_state_tx(&fixture, tx);
                let command = embedded_command(&fixture, &final_business).with_fault(point);
                write_embedded_episode_memory_tx(validated, &command, &final_business, None)
            })
            .is_err());
        assert_eq!(fixture.durable_state(), fixture.state);
        assert_eq!(fixture.revision(), before_revision);
        for table in [
            "work_items",
            "context_episode_anchors",
            "audit_events",
            "runtime_index_outbox",
            "episode_memory_results",
        ] {
            assert_eq!(fixture.count(table), 0, "{point:?}: {table}");
        }
    }
}

#[test]
fn embedded_memory_noop_receipt_uses_final_business_revision_without_rewriting_state() {
    let fixture = Fixture::new();
    let template = fixture.command(false);
    fixture
        .db
        .transaction(|tx| {
            let validated = prepare_embedded_episode_memory_tx(
                tx,
                template.key(),
                template.invocation(),
                &fixture.state,
            )?;
            let final_business = embedded_business_state_tx(&fixture, tx);
            let mut plan = template.plan.clone();
            plan.candidate = final_business.clone();
            let command = fixture.command_from_plan(plan);
            let before: i64 = tx.query_row(
                "SELECT control_revision FROM agent_states WHERE agent_id=?1",
                [&fixture.state.id],
                |row| row.get(0),
            )?;
            let EpisodeMemoryCommit::Applied { receipt, .. } =
                write_embedded_episode_memory_tx(validated, &command, &final_business, None)?
            else {
                panic!("a new no-op phase still commits a receipt")
            };
            assert_eq!(receipt.agent_control_revision, before as u64);
            let after: i64 = tx.query_row(
                "SELECT control_revision FROM agent_states WHERE agent_id=?1",
                [&fixture.state.id],
                |row| row.get(0),
            )?;
            assert_eq!(before, after);
            Ok(())
        })
        .unwrap();
    assert_eq!(fixture.count("episode_memory_results"), 1);
}

#[test]
fn every_write_stage_rolls_back_the_complete_episode_write_set() {
    for fault in [
        EpisodeMemoryFaultPoint::AfterValidation,
        EpisodeMemoryFaultPoint::AfterEpisodeWrite,
        EpisodeMemoryFaultPoint::AfterStateWrite,
        EpisodeMemoryFaultPoint::AfterAuditWrites,
        EpisodeMemoryFaultPoint::AfterIndexWrites,
        EpisodeMemoryFaultPoint::AfterReceiptWrite,
    ] {
        let fixture = Fixture::new();
        let revision = fixture.revision();
        let sequences = fixture.sequences();
        let command = fixture.command(true).with_fault(fault);
        assert!(
            fixture.db.commit_episode_memory(&command).is_err(),
            "{fault:?}"
        );
        assert_eq!(fixture.durable_state(), fixture.state, "{fault:?}");
        assert_eq!(fixture.revision(), revision, "{fault:?}");
        for table in [
            "context_episode_anchors",
            "audit_events",
            "runtime_index_outbox",
            "runtime_index_outbox_watermarks",
            "episode_memory_results",
        ] {
            assert_eq!(fixture.count(table), 0, "{fault:?}: {table}");
        }
        assert_eq!(fixture.sequences(), sequences, "{fault:?}");
    }
}

#[test]
fn business_noop_commits_an_applied_receipt_without_advancing_state_revision() {
    let fixture = Fixture::new();
    let revision = fixture.revision();
    let command = fixture.command(false);
    let EpisodeMemoryCommit::Applied {
        receipt,
        transition,
        episode,
    } = fixture.db.commit_episode_memory(&command).unwrap()
    else {
        panic!("first no-op must be Applied");
    };
    assert!(transition.applied);
    assert!(!receipt.outcome.business_fields_changed);
    assert!(!receipt.outcome.episode_memory_changed);
    assert!(episode.is_none());
    assert_eq!(fixture.revision(), revision);
    assert_eq!(fixture.count("episode_memory_results"), 1);
    assert!(matches!(
        fixture.db.commit_episode_memory(&command).unwrap(),
        EpisodeMemoryCommit::Replayed { .. }
    ));
    assert_eq!(fixture.revision(), revision);
}

#[test]
fn finalized_episode_audit_index_watermark_and_state_share_the_receipt() {
    let fixture = Fixture::new();
    let command = fixture.command(true);
    let EpisodeMemoryCommit::Applied {
        receipt,
        transition,
        episode,
    } = fixture.db.commit_episode_memory(&command).unwrap()
    else {
        panic!("first finalize must be Applied");
    };
    assert_eq!(fixture.durable_state(), *command.candidate());
    assert_eq!(
        receipt.outcome.finalized_episode_id.as_deref(),
        Some("episode-1")
    );
    assert_eq!(episode.unwrap().source_turn_ids, ["turn-1"]);
    assert_eq!(receipt.audit_bindings.len(), 1);
    assert_eq!(receipt.index_bindings.len(), 1);
    assert!(receipt.audit_bindings[0].event_seq > 0);
    assert!(!receipt.audit_bindings[0].event_log_epoch.is_empty());
    assert!(transition.effects.notify_memory_index);
    assert_eq!(fixture.count("context_episode_anchors"), 1);
    assert_eq!(fixture.count("audit_events"), 1);
    assert_eq!(fixture.count("runtime_index_outbox"), 1);
    assert_eq!(fixture.count("episode_memory_results"), 1);
    let connection = fixture.db.connection().unwrap();
    let (produced, updated_at): (i64, String) = connection.query_row(
            "SELECT produced_change_seq, updated_at FROM runtime_index_outbox_watermarks WHERE agent_id = 'agent-a'", [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        ).unwrap();
    assert_eq!(produced, receipt.index_bindings[0].change_seq);
    assert_eq!(
        DateTime::parse_from_rfc3339(&updated_at)
            .unwrap()
            .with_timezone(&Utc),
        fixture.timestamp
    );
}

#[test]
fn replay_after_later_state_advance_returns_original_outcome_without_reinstalling_old_state() {
    let fixture = Fixture::new();
    let command = fixture.command(true);
    let EpisodeMemoryCommit::Applied { receipt, .. } =
        fixture.db.commit_episode_memory(&command).unwrap()
    else {
        panic!("expected Applied");
    };
    let mut later = command.candidate().clone();
    later.turn_index = 2;
    later.current_turn_id = Some("turn-2".into());
    later.working_memory.compression_epoch += 1;
    fixture
        .db
        .agent_states()
        .upsert_for_fixture(&later)
        .unwrap();
    let later_revision = fixture.revision();
    // Consuming the index outbox does not remove historical outcome proof.
    fixture
        .db
        .connection()
        .unwrap()
        .execute("DELETE FROM runtime_index_outbox", [])
        .unwrap();
    let EpisodeMemoryCommit::Replayed { receipt: replay } =
        fixture.db.commit_episode_memory(&command).unwrap()
    else {
        panic!("expected historical replay");
    };
    assert_eq!(replay, receipt);
    assert_eq!(fixture.durable_state(), later);
    assert_eq!(fixture.revision(), later_revision);
    assert_eq!(fixture.count("runtime_index_outbox"), 0);
    assert_eq!(fixture.count("audit_events"), 1);
}

#[test]
fn committed_lost_ack_is_resolved_by_original_digest_and_invocation() {
    let fixture = Fixture::new();
    let command = fixture
        .command(true)
        .with_fault(EpisodeMemoryFaultPoint::AfterCommitBeforeAck);
    let error = fixture.db.commit_episode_memory(&command).unwrap_err();
    assert_eq!(
        super::super::persistence_certainty(&error),
        Some(super::super::PersistenceCertainty::Indeterminate)
    );
    let receipt = fixture
        .db
        .episode_memory_receipt(
            command.key(),
            Some(command.command_digest()),
            command.invocation(),
        )
        .unwrap()
        .unwrap();
    assert_eq!(receipt.outcome.compression_epoch_after, 1);
    assert_eq!(fixture.durable_state(), *command.candidate());
    assert!(matches!(
        fixture.db.commit_episode_memory(&command).unwrap(),
        EpisodeMemoryCommit::Replayed { .. }
    ));
    assert_eq!(fixture.count("context_episode_anchors"), 1);
    assert_eq!(fixture.count("audit_events"), 1);
    assert_eq!(fixture.count("runtime_index_outbox"), 1);
    let wrong = EpisodeMemoryInvocation {
        message_id: "message-other".into(),
        ..command.invocation().clone()
    };
    let error = fixture
        .db
        .episode_memory_receipt(command.key(), None, &wrong)
        .unwrap_err();
    assert_eq!(
        error.downcast_ref::<EpisodeMemoryError>(),
        Some(&EpisodeMemoryError::InvocationConflict)
    );
}

#[test]
fn same_dispatch_different_command_conflicts_before_current_state_occ() {
    let fixture = Fixture::new();
    let command = fixture.command(true);
    fixture.db.commit_episode_memory(&command).unwrap();
    let different = fixture.command(false);
    let error = fixture.db.commit_episode_memory(&different).unwrap_err();
    assert_eq!(
        error.downcast_ref::<EpisodeMemoryError>(),
        Some(&EpisodeMemoryError::CommandConflict)
    );
    assert_eq!(fixture.count("episode_memory_results"), 1);
}

#[test]
fn missing_durable_identity_and_wrong_incarnation_do_not_create_receipts() {
    let fixture = Fixture::new();
    let mut wrong = fixture.command(false);
    wrong.key.identity_incarnation = 2;
    assert!(fixture.db.commit_episode_memory(&wrong).is_err());
    fixture
        .db
        .connection()
        .unwrap()
        .execute("DELETE FROM agent_identities", [])
        .unwrap();
    assert!(fixture
        .db
        .commit_episode_memory(&fixture.command(false))
        .is_err());
    assert_eq!(fixture.count("episode_memory_results"), 0);
    assert_eq!(fixture.durable_state(), fixture.state);
}

#[test]
fn source_refs_must_exist_in_the_same_agent_and_declared_range() {
    for invalid in ["missing", "foreign", "range", "refs"] {
        let fixture = Fixture::new();
        let mut plan = fixture.command(true).plan;
        let episode = plan.finalized_episode.as_mut().unwrap();
        match invalid {
            "missing" => {
                episode.source_turn_ids = vec!["turn-missing".into()];
                episode.source_refs = vec!["turn:turn-missing".into()];
            }
            "foreign" => {
                fixture
                    .db
                    .turn_records()
                    .upsert(&TurnRecord::new("agent-b", "turn-foreign", 1))
                    .unwrap();
                episode.source_turn_ids = vec!["turn-foreign".into()];
                episode.source_refs = vec!["turn:turn-foreign".into()];
            }
            "range" => {
                episode.start_turn_index = 2;
                episode.end_turn_index = 2;
            }
            "refs" => {
                episode.source_refs = vec!["episode:episode-1".into()];
            }
            _ => unreachable!(),
        }
        assert!(
            fixture
                .db
                .commit_episode_memory(&fixture.command_from_plan(plan))
                .is_err(),
            "{invalid}"
        );
        assert_eq!(fixture.durable_state(), fixture.state);
        assert_eq!(fixture.count("context_episode_anchors"), 0);
        assert_eq!(fixture.count("episode_memory_results"), 0);
    }
}

#[test]
fn legacy_episode_without_receipt_is_not_adopted_or_overwritten() {
    let fixture = Fixture::new();
    let command = fixture.command(true);
    let episode = command.plan.finalized_episode.as_ref().unwrap();
    fixture.db.context_episodes().upsert(episode).unwrap();
    let error = fixture.db.commit_episode_memory(&command).unwrap_err();
    assert!(matches!(
        error.downcast_ref::<EpisodeMemoryError>(),
        Some(EpisodeMemoryError::LegacyEpisodeCollision { .. })
    ));
    assert_eq!(fixture.durable_state(), fixture.state);
    assert_eq!(fixture.count("episode_memory_results"), 0);
    assert_eq!(fixture.count("audit_events"), 0);
}

#[test]
fn immutable_episode_id_collision_preserves_existing_content() {
    let fixture = Fixture::new();
    let command = fixture.command(true);
    let mut prior = command.plan.finalized_episode.clone().unwrap();
    prior.objective = Some("different historical content".into());
    fixture.db.context_episodes().upsert(&prior).unwrap();
    let error = fixture.db.commit_episode_memory(&command).unwrap_err();
    assert!(matches!(
        error.downcast_ref::<EpisodeMemoryError>(),
        Some(EpisodeMemoryError::ImmutableEpisodeConflict { .. })
    ));
    assert_eq!(
        fixture
            .db
            .context_episodes()
            .recent_for_agent(&fixture.state.id, 10)
            .unwrap(),
        vec![prior]
    );
    assert_eq!(fixture.durable_state(), fixture.state);
    assert_eq!(fixture.count("episode_memory_results"), 0);
}

#[test]
fn active_builder_already_archived_without_receipt_fences_even_a_nonfinalizing_dispatch() {
    let mut fixture = Fixture::new();
    let finalize = fixture.command(true);
    let episode = finalize.plan.finalized_episode.as_ref().unwrap();
    fixture.db.context_episodes().upsert(episode).unwrap();
    let mut builder = finalize
        .plan
        .candidate
        .working_memory
        .active_episode_builder
        .clone()
        .unwrap();
    builder.id = episode.id.clone();
    builder.start_turn_index = 1;
    builder.latest_turn_index = 1;
    fixture.state.working_memory.active_episode_id = Some(builder.id.clone());
    fixture.state.working_memory.active_episode_builder = Some(builder);
    fixture
        .db
        .agent_states()
        .upsert_for_fixture(&fixture.state)
        .unwrap();
    let command = fixture.command(false);
    assert!(command.plan.finalized_episode.is_none());
    let error = fixture.db.commit_episode_memory(&command).unwrap_err();
    assert!(matches!(
        error.downcast_ref::<EpisodeMemoryError>(),
        Some(EpisodeMemoryError::LegacyEpisodeCollision { .. })
    ));
    assert_eq!(fixture.durable_state(), fixture.state);
    assert_eq!(fixture.count("episode_memory_results"), 0);
}

#[test]
fn candidate_state_without_receipt_is_not_a_success_witness() {
    let fixture = Fixture::new();
    let command = fixture.command(true);
    fixture
        .db
        .agent_states()
        .upsert_for_fixture(command.candidate())
        .unwrap();
    let error = fixture.db.commit_episode_memory(&command).unwrap_err();
    assert!(error
        .downcast_ref::<RuntimeStateTransitionConflict>()
        .is_some());
    assert_eq!(fixture.count("episode_memory_results"), 0);
    assert_eq!(fixture.count("context_episode_anchors"), 0);
}

#[test]
fn receipt_episode_projection_must_match_the_original_payload() {
    let fixture = Fixture::new();
    let command = fixture.command(true);
    fixture.db.commit_episode_memory(&command).unwrap();
    fixture
        .db
        .connection()
        .unwrap()
        .execute(
            "UPDATE episode_memory_results SET finalized_episode_id = 'episode-other'",
            [],
        )
        .unwrap();
    let error = fixture
        .db
        .episode_memory_receipt(
            command.key(),
            Some(command.command_digest()),
            command.invocation(),
        )
        .unwrap_err();
    assert!(error.to_string().contains("columns and payload disagree"));
    assert!(fixture.db.commit_episode_memory(&command).is_err());
    assert_eq!(fixture.count("context_episode_anchors"), 1);
}

#[test]
fn first_attempt_for_an_old_dispatch_does_not_adopt_a_later_state() {
    let fixture = Fixture::new();
    let command = fixture.command(true);
    let mut later = fixture.state.clone();
    later.turn_index = 2;
    later.current_turn_id = Some("turn-2".into());
    fixture
        .db
        .agent_states()
        .upsert_for_fixture(&later)
        .unwrap();
    let revision = fixture.revision();
    let error = fixture.db.commit_episode_memory(&command).unwrap_err();
    assert!(error
        .downcast_ref::<RuntimeStateTransitionConflict>()
        .is_some());
    assert_eq!(fixture.durable_state(), later);
    assert_eq!(fixture.revision(), revision);
    assert_eq!(fixture.count("episode_memory_results"), 0);
    assert_eq!(fixture.count("context_episode_anchors"), 0);
}

#[test]
fn rebasing_an_old_dispatch_expected_state_does_not_ack_an_unwritten_candidate() {
    let fixture = Fixture::new();
    let original = fixture.command(true);
    let mut later = fixture.state.clone();
    later.turn_index = 2;
    later.current_turn_id = Some("turn-2".into());
    fixture
        .db
        .agent_states()
        .upsert_for_fixture(&later)
        .unwrap();
    let revision = fixture.revision();
    let command = EpisodeMemoryTransitionCommand::new(
        original.key.clone(),
        original.invocation.clone(),
        later.clone(),
        original.plan,
        fixture.timestamp,
    )
    .unwrap();
    assert_eq!(command.candidate().turn_index, 1);
    let error = fixture.db.commit_episode_memory(&command).unwrap_err();
    assert!(error.to_string().contains("dispatch turn index mismatch"));
    assert_eq!(fixture.durable_state(), later);
    assert_eq!(fixture.revision(), revision);
    for table in [
        "context_episode_anchors",
        "audit_events",
        "runtime_index_outbox",
        "episode_memory_results",
    ] {
        assert_eq!(fixture.count(table), 0, "{table}");
    }
}

#[test]
fn a_silently_ignored_state_write_rolls_back_instead_of_returning_applied() {
    let fixture = Fixture::new();
    fixture
        .db
        .connection()
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER test_ignore_episode_state BEFORE UPDATE ON agent_states
             BEGIN SELECT RAISE(IGNORE); END;",
        )
        .unwrap();
    let command = fixture.command(true);
    let revision = fixture.revision();
    let error = fixture.db.commit_episode_memory(&command).unwrap_err();
    assert!(error
        .to_string()
        .contains("candidate was not persisted exactly"));
    assert_eq!(fixture.durable_state(), fixture.state);
    assert_eq!(fixture.revision(), revision);
    for table in [
        "context_episode_anchors",
        "audit_events",
        "runtime_index_outbox",
        "episode_memory_results",
    ] {
        assert_eq!(fixture.count(table), 0, "{table}");
    }
}

#[test]
fn dispatch_binding_remains_valid_after_current_turn_id_is_cleared() {
    let mut fixture = Fixture::new();
    fixture.state.current_turn_id = None;
    fixture
        .db
        .agent_states()
        .upsert_for_fixture(&fixture.state)
        .unwrap();
    let command = fixture.command(true);
    let episode = command.plan.finalized_episode.as_ref().unwrap();
    assert_eq!(episode.source_turn_ids, ["turn-1"]);
    assert_eq!(episode.source_refs, ["turn:turn-1"]);
    assert!(command.candidate().current_turn_id.is_none());
    assert!(matches!(
        fixture.db.commit_episode_memory(&command).unwrap(),
        EpisodeMemoryCommit::Applied { .. }
    ));
    assert_eq!(fixture.durable_state(), *command.candidate());
}

#[test]
fn receipt_commit_time_projection_must_match_the_original_payload() {
    let fixture = Fixture::new();
    let command = fixture.command(true);
    fixture.db.commit_episode_memory(&command).unwrap();
    fixture
        .db
        .connection()
        .unwrap()
        .execute(
            "UPDATE episode_memory_results SET committed_at = '2026-10-13T00:00:00+00:00'",
            [],
        )
        .unwrap();
    let error = fixture
        .db
        .episode_memory_receipt(
            command.key(),
            Some(command.command_digest()),
            command.invocation(),
        )
        .unwrap_err();
    assert!(error.to_string().contains("columns and payload disagree"));
    assert!(fixture.db.commit_episode_memory(&command).is_err());
    assert_eq!(fixture.count("context_episode_anchors"), 1);
}
