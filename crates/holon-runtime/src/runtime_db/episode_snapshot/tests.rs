use super::*;
use crate::{
    memory::episode_transition::{EpisodeMemoryOutcome, EpisodeMemoryPlan},
    runtime_db::{
        episode_memory::{EpisodeMemoryCommit, EpisodeMemoryTransitionCommand},
        evidence::{upsert_agent_identity_tx, upsert_agent_state_tx, upsert_message_tx},
        migrations::{apply_migration, ensure_migration_table, MIGRATIONS},
    },
    types::{
        AgentKind, AgentOwnership, AgentProfilePreset, AgentVisibility, EpisodeBoundaryReason,
    },
};

struct Fixture {
    _directory: tempfile::TempDir,
    db: RuntimeDb,
}

fn historical_schema(path: &std::path::Path, version: i64) -> Connection {
    let mut connection = Connection::open(path).unwrap();
    ensure_migration_table(&connection).unwrap();
    for migration in MIGRATIONS.iter().filter(|m| m.version <= version) {
        apply_migration(&mut connection, migration).unwrap();
    }
    connection
}

impl Fixture {
    fn legacy(prepare: impl FnOnce(&Transaction<'_>)) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("runtime.sqlite");
        let mut connection = historical_schema(&path, 89);
        {
            let tx = connection.transaction().unwrap();
            prepare(&tx);
            tx.commit().unwrap();
        }
        drop(connection);
        let db = RuntimeDb::open_and_migrate(path, directory.path().join("runtime.lock")).unwrap();
        Self {
            _directory: directory,
            db,
        }
    }

    fn current(
        &self,
        agent_id: &str,
        incarnation: u64,
        limit: usize,
    ) -> EpisodeMemoryCurrentSnapshot {
        self.db
            .load_episode_memory_snapshot(&scope(agent_id, incarnation), limit, None)
            .unwrap()
            .require_current()
            .unwrap()
    }
}

fn time() -> DateTime<Utc> {
    "2026-10-12T00:00:00Z".parse().unwrap()
}
fn scope(agent_id: &str, incarnation: u64) -> EpisodeMemoryLoadScope {
    EpisodeMemoryLoadScope {
        agent_id: agent_id.into(),
        identity_incarnation: incarnation,
    }
}
fn identity(agent_id: &str) -> AgentIdentityRecord {
    AgentIdentityRecord::new(
        agent_id,
        AgentKind::Named,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    )
}
fn state(agent_id: &str) -> AgentState {
    let mut state = AgentState::new(agent_id);
    state.turn_index = 1;
    state
}
fn episode(agent_id: &str, id: &str, index: u64, owner: Option<&str>) -> ContextEpisodeRecord {
    serde_json::from_value(serde_json::json!({
        "id": id, "agent_id": agent_id, "created_at": time(),
        "finalized_at": time() + chrono::Duration::seconds(i64::try_from(index).unwrap()),
        "start_turn_index": index, "end_turn_index": index, "start_message_count": 0,
        "end_message_count": 1, "boundary_reason": "wait_boundary", "current_work_item_id": owner,
    }))
    .unwrap()
}
fn insert_episode(tx: &Transaction<'_>, record: &ContextEpisodeRecord) {
    tx.execute(
        "INSERT INTO context_episode_anchors (episode_id, agent_id, workspace_id, work_item_id, boundary_reason,
           start_turn_index, end_turn_index, started_at, ended_at, payload_json) VALUES (?1, ?2, ?3, ?4, 'wait_boundary', ?5, ?6, ?7, ?8, ?9)",
        params![record.id, record.agent_id, record.workspace_id, record.current_work_item_id,
            i64::try_from(record.start_turn_index).unwrap(), i64::try_from(record.end_turn_index).unwrap(),
            record.created_at.to_rfc3339(), record.finalized_at.to_rfc3339(), serde_json::to_string(record).unwrap()],
    ).unwrap();
}
fn import_complete(_tx: &Transaction<'_>) {}
fn insert_work(tx: &Transaction<'_>, work: &WorkItemRecord) {
    tx.execute("INSERT INTO work_items (work_item_id, agent_id, state, objective, revision, created_at, updated_at, payload_json)
       VALUES (?1, ?2, ?3, ?4, 1, ?5, ?5, ?6)",
       params![work.id, work.agent_id, serde_json::to_value(&work.state).unwrap().as_str().unwrap(), work.objective,
           work.created_at.to_rfc3339(), serde_json::to_string(work).unwrap()]).unwrap();
}

#[test]
fn retired_episode_import_stays_pending_after_ordinary_write_and_blocks_v134_cutover() {
    let fixture = Fixture::legacy(|tx| {
        upsert_agent_identity_tx(tx, &identity("agent-a")).unwrap();
        upsert_agent_state_tx(tx, &state("agent-a")).unwrap();
        insert_episode(tx, &episode("agent-a", "fixed-before-cutover", 1, None));
    });
    // SQLite upgrades are complete; model a persisted, unfinished file import.
    fixture
        .db
        .transaction(|tx| {
            assert_eq!(
                tx.execute(
                    "UPDATE episode_continuity_seeds
                     SET source_kind = 'legacy_identity_import', import_required = 1
                     WHERE agent_id = 'agent-a'",
                    [],
                )?,
                1
            );
            Ok(())
        })
        .unwrap();
    let appended = episode("agent-a", "ordinary-after-cutover", 2, None);
    fixture.db.context_episodes().upsert(&appended).unwrap();
    let error = fixture
        .db
        .load_episode_memory_snapshot(&scope("agent-a", 1), 12, None)
        .unwrap_err();
    assert!(matches!(
        error.downcast_ref::<EpisodeSnapshotError>(),
        Some(EpisodeSnapshotError::LegacyImportPending)
    ));
    let connection = fixture.db.connection().unwrap();
    assert_eq!(
        connection
            .query_row(
                "SELECT count(*) FROM episode_continuity_imports",
                [],
                |row| { row.get::<_, u64>(0) }
            )
            .unwrap(),
        0
    );
    assert_eq!(
        connection
            .query_row("SELECT count(*) FROM context_episode_anchors", [], |row| {
                row.get::<_, u64>(0)
            })
            .unwrap(),
        2
    );
}

#[test]
fn incremental_upgrade_matches_original_candidates_and_member_qualification() {
    let fixture = Fixture::legacy(|tx| {
        upsert_agent_identity_tx(tx, &identity("agent-a")).unwrap();
        let mut work = WorkItemRecord::new("agent-a", "live work", WorkItemState::Open);
        work.id = "live-work".into();
        insert_work(tx, &work);
        for index in 0..30 {
            let id = format!("episode-\"界-{index:02}");
            let mut row = episode(
                "agent-a",
                &id,
                index % 4,
                (index % 5 == 0).then_some("live-work"),
            );
            // Payload timestamps, not the SQL textual sort order, select recent candidates.
            row.created_at = time() + chrono::Duration::seconds((index % 3) as i64);
            insert_episode(tx, &row);
        }
        import_complete(tx);
    });
    fixture.db.transaction(|tx| {
        let roots = collect_live_episode_roots(tx, "agent-a")?;
        let records = all_episode_rows(tx, "agent-a")?;
        let expected = insert_seed_with_candidates_tx(tx, "reference-agent", None,
            "upgrade_unbound", &roots, false, time(), &records)?;
        capture_members_tx(tx, &expected.id, "upgrade", &roots, records)?;
        let actual: String = tx.query_row(
            "SELECT seed_id FROM episode_continuity_seeds WHERE agent_id='agent-a'", [], |r| r.get(0))?;
        let candidates = |seed: &str| -> Result<String> {
            Ok(tx.query_row("SELECT candidate_payloads_json FROM episode_continuity_seeds WHERE seed_id=?1", [seed], |r|r.get(0))?)
        };
        assert_eq!(candidates(&actual)?, candidates(&expected.id)?);
        let members = |seed: &str| -> Result<Vec<(String,String,String)>> {
            let mut q = tx.prepare("SELECT episode_id,content_digest,qualification_json FROM episode_continuity_members WHERE seed_id=?1 ORDER BY episode_id")?;
            let rows = q.query_map([seed], |r|Ok((r.get(0)?,r.get(1)?,r.get(2)?)))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        };
        assert_eq!(members(&actual)?, members(&expected.id)?);
        Ok(())
    }).unwrap();
}

#[test]
fn incremental_upgrade_preserves_history_above_former_payload_limit() {
    let fixture = Fixture::legacy(|tx| {
        upsert_agent_identity_tx(tx, &identity("agent-a")).unwrap();
        let body = "x".repeat(1024 * 1024);
        for index in 0..65 {
            let mut row = episode("agent-a", &format!("episode-{index:03}"), index, None);
            row.work_summary = Some(body.clone());
            insert_episode(tx, &row);
        }
        import_complete(tx);
    });
    fixture.db.read_for_preparation(|tx| {
        let candidates: String = tx.query_row("SELECT candidate_payloads_json FROM episode_continuity_seeds WHERE agent_id='agent-a'", [], |r|r.get(0))?;
        let candidates: BTreeMap<String,String> = serde_json::from_str(&candidates)?;
        assert_eq!(candidates.len(), 65);
        let members: usize = tx.query_row("SELECT COUNT(*) FROM episode_continuity_members", [], |r|r.get(0))?;
        assert_eq!(members, LEGACY_EPISODE_RECENT_CANDIDATES);
        Ok(())
    }).unwrap();
    assert_eq!(
        fixture.current("agent-a", 1, 30).episodes.len(),
        LEGACY_EPISODE_RECENT_CANDIDATES
    );
}

#[test]
fn upgrade_freezes_all_live_owners_and_recent_candidates_once() {
    let fixture = Fixture::legacy(|tx| {
        upsert_agent_identity_tx(tx, &identity("agent-a")).unwrap();
        upsert_agent_state_tx(tx, &state("agent-a")).unwrap();
        let mut work = WorkItemRecord::new("agent-a", "later resume B", WorkItemState::Completing);
        work.id = "work-b".into();
        insert_work(tx, &work);
        for index in 1..=18 {
            insert_episode(
                tx,
                &episode(
                    "agent-a",
                    &format!("episode-{index}"),
                    index,
                    (index == 1).then_some("work-b"),
                ),
            );
        }
        import_complete(tx);
    });
    let current = fixture.current("agent-a", 1, 30);
    assert_eq!(current.episodes.len(), LEGACY_EPISODE_RECENT_CANDIDATES + 1);
    assert!(current
        .episodes
        .iter()
        .any(|episode| episode.id == "episode-1"));
    assert!(!current
        .episodes
        .iter()
        .any(|episode| episode.id == "episode-2"));
    fixture
        .db
        .transaction(|tx| {
            insert_episode(tx, &episode("agent-a", "late-unqualified", 100, None));
            capture_episode_continuity_upgrade_tx(tx, time())
        })
        .unwrap();
    assert!(!fixture
        .current("agent-a", 1, 30)
        .episodes
        .iter()
        .any(|episode| episode.id == "late-unqualified"));
}

#[test]
fn fresh_namespace_cannot_consume_an_unbound_seed_later() {
    let fixture = Fixture::legacy(|tx| {
        upsert_agent_state_tx(tx, &state("agent-a")).unwrap();
        insert_episode(tx, &episode("agent-a", "old-episode", 1, None));
        import_complete(tx);
    });
    fixture
        .db
        .agent_identities()
        .upsert(&identity("agent-a"))
        .unwrap();
    assert_eq!(
        fixture.current("agent-a", 1, 12).continuity,
        EpisodeContinuityBinding::FreshEmpty
    );
    assert!(fixture.current("agent-a", 1, 12).episodes.is_empty());
    fixture
        .db
        .transaction(|tx| {
            tx.execute(
                "DELETE FROM agent_identities WHERE agent_id = 'agent-a'",
                [],
            )?;
            let error =
                bind_unbound_episode_continuity_tx(tx, &identity("agent-a"), time()).unwrap_err();
            assert_eq!(
                error.downcast_ref::<EpisodeSnapshotError>(),
                Some(&EpisodeSnapshotError::BindingConflict)
            );
            Ok(())
        })
        .unwrap();
}

#[test]
fn explicit_legacy_materialization_binds_only_the_fixed_unbound_seed() {
    let fixture = Fixture::legacy(|tx| {
        upsert_agent_state_tx(tx, &state("agent-a")).unwrap();
        insert_episode(tx, &episode("agent-a", "old-episode", 1, None));
        import_complete(tx);
    });
    fixture
        .db
        .transaction(|tx| {
            let identity = identity("agent-a");
            assert!(bind_unbound_episode_continuity_tx(tx, &identity, time())?);
            upsert_agent_identity_tx(tx, &identity)
        })
        .unwrap();
    assert!(matches!(
        fixture.current("agent-a", 1, 12).continuity,
        EpisodeContinuityBinding::LegacyAdopted { .. }
    ));
    assert_eq!(
        fixture.current("agent-a", 1, 12).episodes[0].id,
        "old-episode"
    );
}

#[test]
fn active_builder_collision_is_checked_outside_the_window_even_at_zero_limit() {
    let fixture = Fixture::legacy(|tx| {
        let mut state = state("agent-a");
        let builder = crate::types::ActiveEpisodeBuilder::new(&state, &Default::default());
        state.working_memory.active_episode_id = Some(builder.id.clone());
        state.working_memory.active_episode_builder = Some(builder.clone());
        upsert_agent_identity_tx(tx, &identity("agent-a")).unwrap();
        upsert_agent_state_tx(tx, &state).unwrap();
        insert_episode(tx, &episode("agent-a", &builder.id, 1, None));
        import_complete(tx);
    });
    let error = fixture
        .db
        .load_episode_memory_snapshot(&scope("agent-a", 1), 0, None)
        .unwrap_err();
    assert!(matches!(
        error.downcast_ref::<EpisodeSnapshotError>(),
        Some(EpisodeSnapshotError::ActiveBuilderCollision { .. })
    ));
}

#[test]
fn window_uses_qualified_k_plus_one_and_preserves_old_order() {
    let fixture = Fixture::legacy(|tx| {
        upsert_agent_identity_tx(tx, &identity("agent-a")).unwrap();
        upsert_agent_state_tx(tx, &state("agent-a")).unwrap();
        for index in 1..=4 {
            insert_episode(
                tx,
                &episode("agent-a", &format!("episode-{index}"), index, None),
            );
        }
        import_complete(tx);
    });
    let current = fixture.current("agent-a", 1, 2);
    assert!(current.has_more);
    assert_eq!(
        current
            .episodes
            .iter()
            .map(|episode| episode.id.as_str())
            .collect::<Vec<_>>(),
        ["episode-3", "episode-4"]
    );
    assert!(fixture.current("agent-a", 1, 0).has_more);
    assert!(fixture.current("agent-a", 1, 0).episodes.is_empty());
}

fn receipt_command(db: &RuntimeDb, episode_id: Option<&str>) -> EpisodeMemoryTransitionCommand {
    let mut state = db.agent_states().latest("agent-a").unwrap().unwrap();
    state.turn_index = 1;
    db.agent_states().upsert_for_fixture(&state).unwrap();
    let mut turn = TurnRecord::new("agent-a", "dispatch-1", 1);
    turn.input_message_ids.push("message-1".into());
    db.turn_records().upsert(&turn).unwrap();
    let mut candidate = state.clone();
    candidate.total_input_tokens = 42;
    let finalized = episode_id.map(|id| {
        let mut record = episode("agent-a", id, 1, None);
        record.source_turn_ids.push(turn.turn_id.clone());
        record.source_refs.push(format!("turn:{}", turn.turn_id));
        record
    });
    let outcome = EpisodeMemoryOutcome {
        episode_memory_changed: finalized.is_some(),
        business_fields_changed: true,
        boundary_reason: finalized
            .as_ref()
            .map(|_| EpisodeBoundaryReason::WaitBoundary),
        finalized_episode_id: finalized.as_ref().map(|episode| episode.id.clone()),
        previous_builder_id: None,
        active_builder_id: None,
        compression_epoch_before: 0,
        compression_epoch_after: 0,
        archived_episode_count_before: 0,
        archived_episode_count_after: 0,
    };
    EpisodeMemoryTransitionCommand::new(
        EpisodeMemoryKey {
            agent_id: "agent-a".into(),
            identity_incarnation: 1,
            actual_dispatch_turn_id: turn.turn_id,
        },
        EpisodeMemoryInvocation {
            message_id: "message-1".into(),
            turn_index: 1,
        },
        state,
        EpisodeMemoryPlan {
            candidate,
            finalized_episode: finalized,
            audit_events: vec![],
            outcome,
        },
        time(),
    )
    .unwrap()
}

#[test]
fn receipt_and_payloads_share_the_same_sqlite_snapshot() {
    let fixture = Fixture::legacy(|tx| {
        upsert_agent_identity_tx(tx, &identity("agent-a")).unwrap();
        upsert_agent_state_tx(tx, &state("agent-a")).unwrap();
        import_complete(tx);
    });
    let command = receipt_command(&fixture.db, Some("new-episode"));
    let mut reader = fixture.db.connection().unwrap();
    let read = reader
        .transaction_with_behavior(TransactionBehavior::Deferred)
        .unwrap();
    assert!(load_identity(&read, "agent-a").unwrap().is_some());
    assert!(matches!(
        fixture.db.commit_episode_memory(&command).unwrap(),
        EpisodeMemoryCommit::Applied { .. }
    ));
    let before = load_episode_memory_snapshot_in(
        &read,
        &scope("agent-a", 1),
        12,
        Some((
            command.key(),
            command.command_digest(),
            command.invocation(),
        )),
    )
    .unwrap()
    .require_current()
    .unwrap();
    assert_eq!(before.state.unwrap().total_input_tokens, 0);
    assert!(before.episodes.is_empty());
    assert!(before.receipt.is_none());
    read.commit().unwrap();
    let after = fixture
        .db
        .load_episode_memory_snapshot(
            &scope("agent-a", 1),
            12,
            Some((
                command.key(),
                command.command_digest(),
                command.invocation(),
            )),
        )
        .unwrap()
        .require_current()
        .unwrap();
    assert_eq!(after.state.unwrap().total_input_tokens, 42);
    assert_eq!(after.episodes[0].id, "new-episode");
    assert!(after.receipt.is_some());
}

#[test]
fn retired_scope_returns_original_receipt_without_any_state_or_episode() {
    let fixture = Fixture::legacy(|tx| {
        upsert_agent_identity_tx(tx, &identity("agent-a")).unwrap();
        upsert_agent_state_tx(tx, &state("agent-a")).unwrap();
        import_complete(tx);
    });
    let command = receipt_command(&fixture.db, None);
    fixture.db.commit_episode_memory(&command).unwrap();
    fixture
        .db
        .transaction(|tx| {
            let mut next = identity("agent-a");
            next.incarnation = 2;
            tx.execute(
                "UPDATE agent_identities SET payload_json = ?1 WHERE agent_id = 'agent-a'",
                [serde_json::to_string(&next)?],
            )?;
            ensure_fresh_episode_continuity_tx(tx, &next, time())
        })
        .unwrap();
    match fixture
        .db
        .load_episode_memory_snapshot(
            &scope("agent-a", 1),
            12,
            Some((
                command.key(),
                command.command_digest(),
                command.invocation(),
            )),
        )
        .unwrap()
    {
        EpisodeMemoryBootstrapSnapshot::Retired {
            current_identity,
            receipt,
            ..
        } => {
            assert_eq!(current_identity.unwrap().incarnation, 2);
            assert_eq!(receipt.unwrap().key, *command.key());
        }
        _ => panic!("retired scope must not return any State or Episode payload"),
    }
    assert!(fixture.current("agent-a", 2, 12).episodes.is_empty());
}

#[test]
fn upgrade_keeps_terminal_tool_annotation_without_adopting_foreign_work() {
    let fixture = Fixture::legacy(|tx| {
        upsert_agent_identity_tx(tx, &identity("agent-a")).unwrap();
        upsert_agent_state_tx(tx, &state("agent-a")).unwrap();
        let mut foreign =
            WorkItemRecord::new("agent-b", "completed work", WorkItemState::Completed);
        foreign.id = "foreign-work".into();
        insert_work(tx, &foreign);
        let mut turn = TurnRecord::new("agent-a", "historical-turn", 1);
        turn.owner = Some(crate::types::TurnOwner::AgentLifecycle {
            agent_id: "agent-a".into(),
        });
        turn.terminal = Some(crate::types::TurnTerminalSummary {
            kind: crate::types::TurnTerminalKind::Completed,
            reason: None,
            no_brief_reason: None,
            completed_at: time(),
            duration_ms: 0,
        });
        super::super::repositories::upsert_turn_record_tx(tx, &turn).unwrap();
        let tool: ToolExecutionRecord = serde_json::from_value(serde_json::json!({
            "id":"historical-tool", "agent_id":"agent-a", "work_item_id":"foreign-work",
            "turn_id":"historical-turn", "tool_name":"fixture", "created_at":time(),
            "authority_class":"runtime_instruction", "status":"success", "input":{}, "output":{}, "summary":"completed"
        })).unwrap();
        super::super::evidence::insert_tool_evidence_tx(tx, &tool).unwrap();
        let mut message = MessageEnvelope::new(
            "agent-a",
            crate::types::MessageKind::InternalFollowup,
            crate::types::MessageOrigin::System {
                subsystem: "fixture".into(),
            },
            crate::types::AuthorityClass::RuntimeInstruction,
            crate::types::Priority::Normal,
            crate::types::MessageBody::Text {
                text: "pending".into(),
            },
        );
        message.id = "tool-reference".into();
        message.source_refs.insert(
            "original_tool".into(),
            "tool_execution:historical-tool:output".into(),
        );
        upsert_message_tx(tx, &message).unwrap();
        let entry = crate::types::QueueEntryRecord {
            message_id: message.id,
            agent_id: "agent-a".into(),
            priority: crate::types::Priority::Normal,
            status: crate::types::QueueEntryStatus::Interjected,
            created_at: time(),
            updated_at: time(),
        };
        tx.execute("INSERT INTO queue_entries(message_id,agent_id,priority,status,created_at,updated_at,payload_json) VALUES(?1,'agent-a','normal','interjected',?2,?2,?3)",
            params![entry.message_id,super::super::repositories::timestamp(time()),serde_json::to_string(&entry).unwrap()]).unwrap();
        import_complete(tx);
    });
    fixture.db.transaction(|tx| {
        let roots: String = tx.query_row("SELECT roots_json FROM episode_continuity_seeds WHERE agent_id='agent-a'", [], |row|row.get(0))?;
        let roots: EpisodeContinuityRoots = serde_json::from_str(&roots)?;
        assert!(roots.record_digests.contains_key("tool_execution:historical-tool"));
        assert!(!roots.work_item_ids.contains("foreign-work"));
        assert!(!roots.record_digests.contains_key("work_item:foreign-work"));
        let tables = tx.prepare("SELECT name FROM sqlite_master WHERE type='table'")?
            .query_map([], |row|row.get::<_,String>(0))?.collect::<rusqlite::Result<BTreeSet<_>>>()?;
        // This compatibility rule never applies to ordinary current closures.
        assert!(collect_live_episode_roots(tx,"agent-a").is_err());
        // Nor does it excuse an independent current Work ownership claim.
        tx.execute("UPDATE agent_states SET payload_json=json_set(payload_json,'$.current_work_item_id','foreign-work') WHERE agent_id='agent-a'", [])?;
        let error = collect_live_episode_roots_with_schema(tx,"agent-a",Some(&tables)).unwrap_err();
        assert!(error.to_string().contains("belongs to another agent"));
        Ok(())
    }).unwrap();
}

#[test]
fn pending_queue_source_refs_close_over_a_terminal_owner_without_terminal_reentry() {
    let fixture = Fixture::legacy(|tx| {
        upsert_agent_identity_tx(tx, &identity("agent-a")).unwrap();
        upsert_agent_state_tx(tx, &state("agent-a")).unwrap();
        let mut work = WorkItemRecord::new(
            "agent-a",
            "terminal but result is pending",
            WorkItemState::Completed,
        );
        work.id = "terminal-owner".into();
        insert_work(tx, &work);
        let mut message = MessageEnvelope::new(
            "agent-a",
            crate::types::MessageKind::InternalFollowup,
            crate::types::MessageOrigin::System {
                subsystem: "fixture".into(),
            },
            crate::types::AuthorityClass::RuntimeInstruction,
            crate::types::Priority::Normal,
            crate::types::MessageBody::Text {
                text: "pending".into(),
            },
        );
        message.id = "pending-message".into();
        message.work_item_id = Some(work.id.clone());
        message
            .source_refs
            .insert("old_context".into(), "episode:explicit-episode".into());
        upsert_message_tx(tx, &message).unwrap();
        let entry = crate::types::QueueEntryRecord {
            message_id: message.id.clone(),
            agent_id: message.agent_id.clone(),
            priority: message.priority,
            status: crate::types::QueueEntryStatus::Interjected,
            created_at: time(),
            updated_at: time(),
        };
        tx.execute("INSERT INTO queue_entries (message_id, agent_id, priority, status, created_at, updated_at, payload_json)
           VALUES ('pending-message', 'agent-a', 'normal', 'interjected', ?1, ?1, ?2)", params![crate::runtime_db::repositories::timestamp(time()), serde_json::to_string(&entry).unwrap()]).unwrap();
        insert_episode(tx, &episode("agent-a", "owner-episode", 1, Some(&work.id)));
        insert_episode(tx, &episode("agent-a", "explicit-episode", 2, None));
        for index in 3..=20 {
            insert_episode(
                tx,
                &episode("agent-a", &format!("recent-{index}"), index, None),
            );
        }
        import_complete(tx);
    });
    let current = fixture.current("agent-a", 1, 30);
    assert!(current
        .episodes
        .iter()
        .any(|episode| episode.id == "owner-episode"));
    assert!(current
        .episodes
        .iter()
        .any(|episode| episode.id == "explicit-episode"));
}
fn insert_attempt(tx: &Transaction<'_>, attempt: &ExecutionAttempt) {
    tx.execute("INSERT INTO execution_protocol_attempts (agent_id, attempt_id, lifecycle_state,
       source_identity_json, source_generation, recovery_of_attempt_id, terminal_outcome_id, payload_json)
       VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
       params![attempt.agent_id, attempt.attempt_id, serde_json::to_value(attempt.state).unwrap().as_str().unwrap(),
         serde_json::to_string(&attempt.source.identity).unwrap(), i64::try_from(attempt.source.generation).unwrap(), attempt.recovery_of_attempt_id,
         attempt.terminal_outcome_id, serde_json::to_string(attempt).unwrap()]).unwrap();
}

fn recovery_fixture(queued_only: bool) -> Fixture {
    recovery_fixture_with(queued_only, |_, _| {})
}

fn recovery_fixture_with(
    queued_only: bool,
    mutate: impl FnOnce(&Transaction<'_>, &mut MessageEnvelope),
) -> Fixture {
    Fixture::legacy(|tx| {
        upsert_agent_identity_tx(tx, &identity("agent-a")).unwrap();
        upsert_agent_state_tx(tx, &state("agent-a")).unwrap();
        let mut root = MessageEnvelope::new(
            "agent-a",
            crate::types::MessageKind::InternalFollowup,
            crate::types::MessageOrigin::System {
                subsystem: "fixture".into(),
            },
            crate::types::AuthorityClass::RuntimeInstruction,
            crate::types::Priority::Normal,
            crate::types::MessageBody::Text {
                text: "original command".into(),
            },
        );
        root.id = "root-message".into();
        root.turn_id = Some("root-turn".into());
        root.source_refs
            .insert("context".into(), "episode:recovery-root-episode".into());
        let root = crate::runtime_db::evidence::append_message_tx(tx, &root)
            .unwrap()
            .0;
        let mut turn = TurnRecord::new("agent-a", "root-turn", 1);
        turn.owner = Some(crate::types::TurnOwner::Command);
        turn.trigger = Some(crate::types::TurnTriggerSummary::from_message(&root));
        turn.input_message_ids.push(root.id.clone());
        turn.terminal = Some(crate::types::TurnTerminalSummary {
            kind: crate::types::TurnTerminalKind::DeferredToFallback,
            reason: None,
            no_brief_reason: None,
            completed_at: time(),
            duration_ms: 0,
        });
        crate::runtime_db::repositories::upsert_turn_record_tx(tx, &turn).unwrap();
        let predecessor: ExecutionAttempt = serde_json::from_value(serde_json::json!({
            "attempt_id": "settled-predecessor", "agent_id": "agent-a", "source_message_id": root.id,
            "source": { "identity": { "kind": "queue_message", "message_id": root.id }, "generation": 1 },
            "binding": { "kind": "command" },
            "provenance": { "origin": "system", "trust": "runtime_instruction", "priority": "normal" },
            "admitted_fences": { "source_revision": 1, "agent_control_revision": 1, "host_registry_revision": 1 },
            "state": "settled", "turn_id": turn.turn_id, "terminal_outcome_id": "root-outcome", "admitted_at": time().to_rfc3339(),
        })).unwrap();
        insert_attempt(tx, &predecessor);
        let outcome = crate::domain::execution_protocol::ExecutionOutcomeRecord {
            outcome_id: "root-outcome".into(),
            attempt_id: predecessor.attempt_id.clone(),
            outcome: crate::domain::execution_protocol::ExecutionOutcome::Command(
                crate::domain::execution_protocol::CommandResult::Applied {
                    references: Vec::new(),
                },
            ),
            created_at: time().to_rfc3339(),
        };
        tx.execute("INSERT INTO execution_protocol_outcomes (agent_id, outcome_id, attempt_id, payload_json)
           VALUES ('agent-a', 'root-outcome', 'settled-predecessor', ?1)", [serde_json::to_string(&outcome).unwrap()]).unwrap();
        let mut recovery = MessageEnvelope::new(
            "agent-a",
            crate::types::MessageKind::InternalFollowup,
            crate::types::MessageOrigin::System {
                subsystem: "model_lineage_recovery".into(),
            },
            crate::types::AuthorityClass::RuntimeInstruction,
            crate::types::Priority::Next,
            crate::types::MessageBody::Text {
                text: "recover".into(),
            },
        )
        .with_admission(
            crate::types::MessageDeliverySurface::RuntimeSystem,
            crate::types::AdmissionContext::RuntimeOwned,
        );
        recovery.id = if queued_only {
            "queued-recovery"
        } else {
            "live-recovery-message"
        }
        .into();
        recovery.created_at = time();
        recovery.causation_id = Some(root.id.clone());
        recovery
            .source_refs
            .insert("source_message_id".into(), root.id.clone());
        recovery
            .source_refs
            .insert("source_turn_id".into(), turn.turn_id.clone());
        recovery.metadata = Some(serde_json::json!({ "provider_recovery": {
            "fallback_model_ref": "openai/gpt-5.4", "source_message_id": root.id,
            "source_turn_id": turn.turn_id, "source_terminal_kind": "deferred_to_fallback", "source_round": 1,
        }}));
        mutate(tx, &mut recovery);
        let recovery = crate::runtime_db::evidence::append_message_tx(tx, &recovery)
            .unwrap()
            .0;
        if queued_only {
            let entry = crate::types::QueueEntryRecord {
                message_id: recovery.id.clone(),
                agent_id: recovery.agent_id.clone(),
                priority: recovery.priority,
                status: crate::types::QueueEntryStatus::Queued,
                created_at: time(),
                updated_at: time(),
            };
            tx.execute("INSERT INTO queue_entries (message_id, agent_id, priority, status, created_at, updated_at, payload_json)
                VALUES ('queued-recovery', 'agent-a', 'next', 'queued', ?1, ?1, ?2)", params![crate::runtime_db::repositories::timestamp(time()), serde_json::to_string(&entry).unwrap()]).unwrap();
        } else {
            let mut live = predecessor.clone();
            live.attempt_id = "live-recovery".into();
            live.source_message_id = Some(recovery.id.clone());
            live.turn_id = Some("live-recovery-turn".into());
            live.source.identity = ExecutionSourceIdentity::RuntimeRecovery {
                recovery_id: recovery.id.clone(),
            };
            live.source.generation = recovery.message_seq.unwrap();
            live.admitted_fences.source_revision = live.source.generation;
            let mut started = TurnRecord::new("agent-a", "live-recovery-turn", 2);
            started.owner = Some(crate::types::TurnOwner::Command);
            started.trigger = Some(crate::types::TurnTriggerSummary::from_message(&recovery));
            started.input_message_ids = vec![recovery.id.clone()];
            crate::runtime_db::repositories::upsert_turn_record_tx(tx, &started).unwrap();
            live.recovery_of_attempt_id = Some(predecessor.attempt_id.clone());
            live.state = crate::domain::execution_protocol::ExecutionAttemptState::Open;
            live.terminal_outcome_id = None;
            insert_attempt(tx, &live);
        }
        insert_episode(tx, &episode("agent-a", "recovery-root-episode", 1, None));
        for index in 2..=20 {
            insert_episode(
                tx,
                &episode("agent-a", &format!("recent-{index}"), index, None),
            );
        }
        import_complete(tx);
    })
}

#[test]
fn live_unbound_recovery_follows_its_settled_predecessor_outside_the_recent_window() {
    let fixture = recovery_fixture(false);
    assert!(fixture
        .current("agent-a", 1, 30)
        .episodes
        .iter()
        .any(|episode| episode.id == "recovery-root-episode"));
}

#[test]
fn queued_unbound_provider_recovery_resolves_typed_raw_source_ids_before_admission() {
    let fixture = recovery_fixture(true);
    assert!(fixture
        .current("agent-a", 1, 30)
        .episodes
        .iter()
        .any(|episode| episode.id == "recovery-root-episode"));
}

fn assert_rejected_recovery_is_frozen(fixture: &Fixture, expected: &str) {
    assert!(!fixture
        .current("agent-a", 1, 30)
        .episodes
        .iter()
        .any(|episode| episode.id == "recovery-root-episode"));
    fixture.db.read_for_preparation(|tx| {
        let roots_json: String = tx.query_row(
            "SELECT roots_json FROM episode_continuity_seeds WHERE agent_id='agent-a'",
            [], |row| row.get(0),
        )?;
        let roots: EpisodeContinuityRoots = serde_json::from_str(&roots_json)?;
        assert!(roots.record_digests.contains_key("message:queued-recovery"));
        assert!(!roots.source_refs.contains("episode:recovery-root-episode"));
        assert!(!roots.work_item_ids.contains("asserted-work"));

        let mut protocol = crate::domain::execution_protocol::ExecutionProtocolState::empty("agent-a");
        for payload in payloads(tx,
            "SELECT payload_json FROM execution_protocol_attempts WHERE agent_id=?1", "agent-a")? {
            let attempt: ExecutionAttempt = serde_json::from_str(&payload)?;
            protocol.attempts.insert(attempt.attempt_id.clone(), attempt);
        }
        for payload in payloads(tx,
            "SELECT payload_json FROM execution_protocol_outcomes WHERE agent_id=?1", "agent-a")? {
            let outcome: crate::domain::execution_protocol::ExecutionOutcomeRecord = serde_json::from_str(&payload)?;
            protocol.outcomes.insert(outcome.outcome_id.clone(), outcome);
        }
        let recovery: MessageEnvelope = serde_json::from_str(&tx.query_row(
            "SELECT payload_json FROM messages WHERE agent_id='agent-a' AND evidence_id='queued-recovery'",
            [], |row| row.get::<_, String>(0),
        )?)?;
        let error = crate::runtime::provider_recovery::resolve_with(
            &recovery, &protocol,
            |id| tx.query_row("SELECT payload_json FROM messages WHERE agent_id='agent-a' AND evidence_id=?1",
                [id], |row| row.get::<_, String>(0)).optional()?.map(|payload| serde_json::from_str(&payload).map_err(anyhow::Error::from)).transpose(),
            |id| tx.query_row("SELECT payload_json FROM turn_records WHERE agent_id='agent-a' AND turn_id=?1",
                [id], |row| row.get::<_, String>(0)).optional()?.map(|payload| serde_json::from_str(&payload).map_err(anyhow::Error::from)).transpose(),
        ).unwrap_err();
        assert!(error.to_string().contains(expected), "{error:#}");
        let error = collect_live_episode_roots(tx, "agent-a").unwrap_err();
        assert!(error.is::<ProviderRecoveryContinuityMismatch>(), "{error:#}");
        Ok(())
    }).unwrap();
}

#[test]
fn upgrade_freezes_recovery_binding_rejection_without_adopting_its_asserted_owners() {
    let fixture = recovery_fixture_with(true, |_, recovery| {
        recovery.work_item_id = Some("asserted-work".into());
    });
    assert_rejected_recovery_is_frozen(&fixture, "provider recovery binding mismatch");
    fixture.db.read_for_preparation(|tx| {
        let work: String = tx.query_row(
            "SELECT work_item_id FROM messages WHERE agent_id='agent-a' AND evidence_id='queued-recovery'",
            [], |row| row.get(0),
        )?;
        assert_eq!(work, "asserted-work", "upgrade must not rewrite recovery authority");
        Ok(())
    }).unwrap();
}

#[test]
fn upgrade_keeps_missing_legacy_turn_owner_rejected_without_backfilling_it() {
    let fixture = recovery_fixture_with(true, |tx, _| {
        tx.execute("UPDATE turn_records SET owner_kind=NULL, owner_id=NULL,
            payload_json=json_remove(payload_json,'$.owner') WHERE agent_id='agent-a' AND turn_id='root-turn'", []).unwrap();
        tx.execute(
            "UPDATE execution_protocol_attempts SET payload_json=json_set(payload_json,
            '$.binding',json('{\"kind\":\"agent_lifecycle\",\"agent_id\":\"agent-a\"}'))
            WHERE agent_id='agent-a' AND attempt_id='settled-predecessor'",
            [],
        )
        .unwrap();
    });
    assert_rejected_recovery_is_frozen(&fixture, "provider recovery binding mismatch");
}

#[test]
fn upgrade_keeps_ambiguous_recovery_predecessors_rejected() {
    let fixture = recovery_fixture_with(true, |tx, _| {
        tx.execute("INSERT INTO execution_protocol_attempts SELECT agent_id,'other-predecessor',
            lifecycle_state,source_identity_json,source_generation,recovery_of_attempt_id,'other-outcome',
            json_set(payload_json,'$.attempt_id','other-predecessor','$.terminal_outcome_id','other-outcome')
            FROM execution_protocol_attempts WHERE attempt_id='settled-predecessor'", []).unwrap();
        tx.execute("INSERT INTO execution_protocol_outcomes SELECT agent_id,'other-outcome','other-predecessor',
            json_set(payload_json,'$.outcome_id','other-outcome','$.attempt_id','other-predecessor')
            FROM execution_protocol_outcomes WHERE outcome_id='root-outcome'", []).unwrap();
    });
    assert_rejected_recovery_is_frozen(&fixture, "provider recovery predecessor ambiguous");
}

#[test]
fn upgrade_does_not_hide_malformed_recovery_source_payload() {
    let fixture = recovery_fixture(true);
    fixture.db.transaction(|tx| {
        tx.execute("UPDATE turn_records SET payload_json='{}' WHERE agent_id='agent-a' AND turn_id='root-turn'", [])?;
        let tables = tx.prepare("SELECT name FROM sqlite_master WHERE type='table'")?
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<BTreeSet<_>>>()?;
        let error = collect_live_episode_roots_with_schema(tx, "agent-a", Some(&tables)).unwrap_err();
        assert!(!error.is::<ProviderRecoveryContinuityMismatch>(), "{error:#}");
        assert!(error.to_string().contains("missing field"), "{error:#}");
        Ok(())
    }).unwrap();
}

#[test]
fn upgrade_does_not_hide_foreign_recovery_source_projection() {
    let fixture = recovery_fixture(true);
    fixture.db.transaction(|tx| {
        tx.execute("UPDATE turn_records SET payload_json=json_set(payload_json,'$.agent_id','foreign-agent')
            WHERE agent_id='agent-a' AND turn_id='root-turn'", [])?;
        let tables = tx.prepare("SELECT name FROM sqlite_master WHERE type='table'")?
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<BTreeSet<_>>>()?;
        let error = collect_live_episode_roots_with_schema(tx, "agent-a", Some(&tables)).unwrap_err();
        assert!(!error.is::<ProviderRecoveryContinuityMismatch>(), "{error:#}");
        assert!(error.to_string().contains("source projection mismatch"), "{error:#}");
        Ok(())
    }).unwrap();
}

fn capture_continuity_warnings(run: impl FnOnce()) -> String {
    use std::{
        io::{self, Write},
        sync::{Arc, Mutex},
    };

    // The subscriber must NOT cap its `max_level_hint` below DEBUG (for
    // example via `with_max_level(WARN)` or a WARN `LevelFilter`). The
    // tracing callsite interest cache is process-global and is seeded by
    // whichever subscriber runs first; a WARN-capped hint would cache
    // Interest::NEVER for DEBUG callsites and starve other in-process
    // test subscribers (see the WriteLogProbe reader_reprepare tests in
    // transitions/ and issue #5016). WARN-only *output* is enforced below
    // in the event formatter instead of via a level filter.
    struct WarnOnlyOutputFormat(tracing_subscriber::fmt::format::Format);
    impl<S, N> tracing_subscriber::fmt::FormatEvent<S, N> for WarnOnlyOutputFormat
    where
        S: tracing::Subscriber + for<'a> tracing_subscriber::registry::LookupSpan<'a> + 'static,
        N: for<'a> tracing_subscriber::fmt::FormatFields<'a> + 'static,
    {
        fn format_event(
            &self,
            ctx: &tracing_subscriber::fmt::FmtContext<'_, S, N>,
            writer: tracing_subscriber::fmt::format::Writer<'_>,
            event: &tracing::Event<'_>,
        ) -> std::fmt::Result {
            if *event.metadata().level() > tracing::Level::WARN {
                return Ok(());
            }
            self.0.format_event(ctx, writer, event)
        }
    }

    #[derive(Clone, Default)]
    struct Log(Arc<Mutex<Vec<u8>>>);
    impl Write for Log {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().write(bytes)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    let output = Log::default();
    let writer = output.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .event_format(WarnOnlyOutputFormat(
            tracing_subscriber::fmt::format::Format::default().with_ansi(false),
        ))
        .finish();
    tracing::subscriber::with_default(subscriber, run);
    let bytes = output.0.lock().unwrap().clone();
    String::from_utf8(bytes).unwrap()
}

#[test]
fn v94_truncates_deep_message_refs_and_completes_pre_server_storage_preparation() {
    use crate::types::{
        AuthorityClass, MessageBody, MessageKind, MessageOrigin, Priority, QueueEntryRecord,
        QueueEntryStatus,
    };

    let home = tempfile::tempdir().unwrap();
    let config =
        crate::config::AppConfig::load_with_home_for_config_inspection(Some(home.path().into()))
            .unwrap();
    let path = config.runtime_db_path();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut connection = historical_schema(&path, 93);
    let tx = connection.transaction().unwrap();
    upsert_agent_identity_tx(&tx, &identity("agent-a")).unwrap();
    upsert_agent_state_tx(&tx, &state("agent-a")).unwrap();
    for index in 0..=CONTINUITY_MAX_REF_DEPTH + 2 {
        let mut message = MessageEnvelope::new(
            "agent-a",
            MessageKind::InternalFollowup,
            MessageOrigin::System {
                subsystem: "fixture".into(),
            },
            AuthorityClass::RuntimeInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: "historical reference".into(),
            },
        );
        message.id = format!("history-message-{index}");
        if index < CONTINUITY_MAX_REF_DEPTH + 2 {
            message.source_refs.insert(
                "previous".into(),
                format!("message:history-message-{}", index + 1),
            );
        }
        upsert_message_tx(&tx, &message).unwrap();
        if index == 0 {
            crate::runtime_db::repositories::upsert_queue_entry_tx(
                &tx,
                &QueueEntryRecord {
                    message_id: message.id,
                    agent_id: "agent-a".into(),
                    priority: Priority::Normal,
                    status: QueueEntryStatus::Queued,
                    created_at: message.created_at,
                    updated_at: message.created_at,
                },
            )
            .unwrap();
        }
    }
    import_complete(&tx);
    tx.commit().unwrap();
    drop(connection);

    let warnings = capture_continuity_warnings(|| {
        crate::host::RuntimeHost::prepare_runtime_storage(&config).unwrap();
    });
    let cutoff = CONTINUITY_MAX_REF_DEPTH + 1;
    assert_truncation_warning(
        &warnings,
        "episode",
        "message",
        &format!("history-message-{cutoff}"),
    );
    let db = Connection::open(&path).unwrap();
    assert_eq!(
        db.query_row(
            "SELECT name FROM schema_migrations WHERE version=94",
            [],
            |r| r.get::<_, String>(0)
        )
        .unwrap(),
        "explicit_episode_continuity"
    );
    let json: String = db
        .query_row(
            "SELECT roots_json FROM episode_continuity_seeds WHERE agent_id='agent-a'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let roots: EpisodeContinuityRoots = serde_json::from_str(&json).unwrap();
    assert!(roots.record_digests.contains_key(&format!(
        "message:history-message-{CONTINUITY_MAX_REF_DEPTH}"
    )));
    assert!(!roots
        .record_digests
        .contains_key(&format!("message:history-message-{cutoff}")));
    assert!(!roots
        .source_refs
        .contains(&format!("message:history-message-{cutoff}")));
    assert_eq!(db.query_row(
        "SELECT COUNT(*) FROM messages WHERE agent_id='agent-a' AND evidence_id LIKE 'history-message-%'",
        [],
        |r|r.get::<_, usize>(0),
    ).unwrap(), CONTINUITY_MAX_REF_DEPTH + 3);
}

fn assert_truncation_warning(warnings: &str, closure: &str, kind: &str, id: &str) {
    let matching: Vec<_> = warnings
        .lines()
        .filter(|line| {
            line.contains("continuity reference depth truncated")
                && line.contains(&format!("closure=\"{closure}\""))
        })
        .collect();
    assert_eq!(matching.len(), 1, "{warnings}");
    let warning = matching[0];
    for field in [
        "agent_id=\"agent-a\"".to_owned(),
        format!("reference_kind=\"{kind}\""),
        format!("reference_id=\"{id}\""),
        format!("depth={}", CONTINUITY_MAX_REF_DEPTH + 1),
        format!("max_depth={CONTINUITY_MAX_REF_DEPTH}"),
    ] {
        assert!(warning.contains(&field), "{warning} missing {field}");
    }
}

#[test]
fn work_checkpoint_truncates_only_past_the_shared_depth_boundary() {
    let directory = tempfile::tempdir().unwrap();
    let mut connection = historical_schema(&directory.path().join("runtime.sqlite"), 93);
    let tx = connection.transaction().unwrap();
    upsert_agent_identity_tx(&tx, &identity("agent-a")).unwrap();
    let cutoff = CONTINUITY_MAX_REF_DEPTH / 2;
    for index in 0..=cutoff + 1 {
        let mut work = WorkItemRecord::new("agent-a", "historical work", WorkItemState::Completed);
        work.id = format!("history-work-{index}");
        work.blocked_by_wait_id = Some(format!("history-wait-{index}"));
        insert_work(&tx, &work);
        let wait: WaitConditionRecord = serde_json::from_value(serde_json::json!({
            "id": format!("history-wait-{index}"), "agent_id": "agent-a",
            "status": "resolved", "kind": "operator", "waiting_for": "fixture",
            "wake_sources": [], "created_at": time(), "updated_at": time(),
            "work_item_id": format!("history-work-{}", index + 1),
        }))
        .unwrap();
        tx.execute(
            "INSERT INTO wait_conditions(wait_condition_id,agent_id,status,kind,
                waiting_for,created_at,updated_at,payload_json)
             VALUES(?1,'agent-a','resolved','operator','fixture',?2,?2,?3)",
            params![
                wait.id,
                time().to_rfc3339(),
                serde_json::to_string(&wait).unwrap()
            ],
        )
        .unwrap();
    }
    let roots = EpisodeContinuityRoots {
        work_item_ids: BTreeSet::from(["history-work-0".into()]),
        ..Default::default()
    };
    let warnings = capture_continuity_warnings(|| {
        let (checkpoint, _) =
            work_checkpoint::capture(&tx, "agent-a", None, &roots, 0, false).unwrap();
        assert!(checkpoint
            .record_digests
            .contains_key(&format!("work_item:history-work-{cutoff}")));
        assert!(checkpoint
            .record_digests
            .contains_key(&format!("wait:history-wait-{}", cutoff - 1)));
        assert!(!checkpoint
            .record_digests
            .contains_key(&format!("wait:history-wait-{cutoff}")));
        assert!(!checkpoint
            .unavailable_refs
            .contains(&format!("wait:history-wait-{cutoff}")));
    });
    assert_truncation_warning(
        &warnings,
        "work_checkpoint_owners",
        "wait",
        &format!("history-wait-{cutoff}"),
    );
}

fn historical_wait_chain_fixture(first_active: bool) -> Fixture {
    Fixture::legacy(|tx| {
        upsert_agent_identity_tx(tx, &identity("agent-a")).unwrap();
        let mut agent = state("agent-a");
        agent.current_turn_id = Some("history-turn-0".into());
        upsert_agent_state_tx(tx, &agent).unwrap();
        for index in 0..72 {
            let mut turn = TurnRecord::new("agent-a", &format!("history-turn-{index}"), index + 1);
            turn.waiting_condition_ids
                .push(format!("history-wait-{index}"));
            turn.terminal = Some(crate::types::TurnTerminalSummary {
                kind: crate::types::TurnTerminalKind::Completed,
                reason: None,
                no_brief_reason: None,
                completed_at: time(),
                duration_ms: 0,
            });
            crate::runtime_db::repositories::upsert_turn_record_tx(tx, &turn).unwrap();
            let wait: WaitConditionRecord = serde_json::from_value(serde_json::json!({
                "id": format!("history-wait-{index}"), "agent_id": "agent-a",
                "status": if first_active && index == 0 { "active" } else { "resolved" },
                "kind": "operator", "waiting_for": "fixture", "wake_sources": [],
                "created_at": time(), "updated_at": time(),
                "turn_id": (index < 71).then(|| format!("history-turn-{}", index + 1)),
            }))
            .unwrap();
            tx.execute("INSERT INTO wait_conditions(wait_condition_id,agent_id,status,kind,
                waiting_for,created_at,updated_at,payload_json) VALUES(?1,'agent-a',?2,'operator','fixture',?3,?3,?4)",
                params![wait.id, if first_active && index == 0 { "active" } else { "resolved" },
                    time().to_rfc3339(), serde_json::to_string(&wait).unwrap()]).unwrap();
        }
        import_complete(tx);
    })
}

#[test]
fn upgrade_keeps_terminal_wait_evidence_without_unbounded_historical_backlinks() {
    let fixture = historical_wait_chain_fixture(false);
    fixture
        .db
        .read_for_preparation(|tx| {
            let roots_json: String = tx.query_row(
                "SELECT roots_json FROM episode_continuity_seeds WHERE agent_id='agent-a'",
                [],
                |r| r.get(0),
            )?;
            let roots: EpisodeContinuityRoots = serde_json::from_str(&roots_json)?;
            assert!(roots.record_digests.contains_key("wait:history-wait-0"));
            assert!(!roots.record_digests.contains_key("turn:history-turn-1"));
            Ok(())
        })
        .unwrap();
    let boundary = CONTINUITY_MAX_REF_DEPTH / 2;
    let skipped = format!("history-wait-{boundary}");
    let warnings = capture_continuity_warnings(|| {
        fixture
            .db
            .transaction(|tx| {
                let live_roots = collect_live_episode_roots(tx, "agent-a")?;
                assert!(live_roots
                    .record_digests
                    .contains_key(&format!("turn:history-turn-{boundary}")));
                // An in-bound Wait independently seeds the Work input closure.
                assert!(live_roots
                    .record_digests
                    .contains_key(&format!("wait:{skipped}")));
                Ok(())
            })
            .unwrap();
    });
    assert_truncation_warning(&warnings, "episode", "wait", &skipped);
}

#[test]
fn upgrade_still_expands_active_waits_into_their_actual_continuations() {
    let fixture = historical_wait_chain_fixture(true);
    fixture
        .db
        .read_for_preparation(|tx| {
            let roots_json: String = tx.query_row(
                "SELECT roots_json FROM episode_continuity_seeds WHERE agent_id='agent-a'",
                [],
                |r| r.get(0),
            )?;
            let roots: EpisodeContinuityRoots = serde_json::from_str(&roots_json)?;
            assert!(roots.record_digests.contains_key("wait:history-wait-0"));
            assert!(roots.record_digests.contains_key("turn:history-turn-1"));
            assert!(roots.record_digests.contains_key("wait:history-wait-1"));
            assert!(!roots.record_digests.contains_key("turn:history-turn-2"));
            Ok(())
        })
        .unwrap();
}

#[test]
fn upgrade_does_not_mint_turn_proof_for_a_closed_quarantined_pre_turn_claim() {
    let fixture = Fixture::legacy(|tx| {
        upsert_agent_identity_tx(tx, &identity("agent-a")).unwrap();
        upsert_agent_state_tx(tx, &state("agent-a")).unwrap();
        let mut source = MessageEnvelope::new(
            "agent-a",
            crate::types::MessageKind::SystemTick,
            crate::types::MessageOrigin::System {
                subsystem: "fixture".into(),
            },
            crate::types::AuthorityClass::RuntimeInstruction,
            crate::types::Priority::Normal,
            crate::types::MessageBody::Text {
                text: "fixture".into(),
            },
        );
        source.id = "quarantined-source".into();
        source.turn_id = Some("never-started-turn".into());
        let source = crate::runtime_db::evidence::append_message_tx(tx, &source)
            .unwrap()
            .0;
        let queue = crate::types::QueueEntryRecord {
            message_id: source.id.clone(),
            agent_id: source.agent_id.clone(),
            priority: source.priority,
            status: crate::types::QueueEntryStatus::Quarantined,
            created_at: time(),
            updated_at: time(),
        };
        tx.execute("INSERT INTO queue_entries(message_id,agent_id,priority,status,created_at,updated_at,payload_json)
            VALUES(?1,'agent-a','normal','quarantined',?2,?2,?3)",
            params![source.id,time().to_rfc3339(),serde_json::to_string(&queue).unwrap()]).unwrap();
        let attempt: ExecutionAttempt = serde_json::from_value(serde_json::json!({
            "attempt_id":"closed-claim","agent_id":"agent-a","source_message_id":source.id,
            "source":{"identity":{"kind":"queue_message","message_id":source.id},"generation":source.message_seq.unwrap()},
            "binding":{"kind":"agent_lifecycle","agent_id":"agent-a"},
            "provenance":{"origin":"system","trust":"runtime_instruction","priority":"normal"},
            "admitted_fences":{"source_revision":source.message_seq.unwrap(),"agent_control_revision":1,"host_registry_revision":1},
            "state":"interrupted","turn_id":"never-started-turn","terminal_outcome_id":"closed-outcome","admitted_at":time().to_rfc3339()
        })).unwrap();
        insert_attempt(tx, &attempt);
        tx.execute("INSERT INTO execution_protocol_outcomes(agent_id,outcome_id,attempt_id,payload_json)
            VALUES('agent-a','closed-outcome','closed-claim',?1)",
            [serde_json::json!({"outcome_id":"closed-outcome","attempt_id":"closed-claim",
                "outcome":{"owner":"conversation","outcome":{"kind":"interrupted","reason":"fixture"}},
                "created_at":time().to_rfc3339()}).to_string()]).unwrap();
        import_complete(tx);
    });
    fixture.db.transaction(|tx| {
        let roots: String = tx.query_row("SELECT roots_json FROM episode_continuity_seeds WHERE agent_id='agent-a'", [], |r|r.get(0))?;
        let roots: EpisodeContinuityRoots = serde_json::from_str(&roots)?;
        assert!(!roots.record_digests.contains_key("attempt:closed-claim"));
        let payload: String = tx.query_row("SELECT payload_json FROM execution_protocol_attempts WHERE attempt_id='closed-claim'", [], |r|r.get(0))?;
        let attempt: ExecutionAttempt = serde_json::from_str(&payload)?;
        let tables = tx.prepare("SELECT name FROM sqlite_master WHERE type='table'")?
            .query_map([], |r|r.get::<_,String>(0))?.collect::<rusqlite::Result<BTreeSet<_>>>()?;
        assert!(quarantined_unstarted_claim_is_closed(tx, &attempt, &tables)?);
        let mut started = attempt.clone(); started.run_id = Some("actual-run".into());
        assert!(!quarantined_unstarted_claim_is_closed(tx, &started, &tables)?);
        let mut changed = attempt.clone(); changed.admitted_fences.source_revision += 1;
        assert!(!quarantined_unstarted_claim_is_closed(tx, &changed, &tables)?);
        let mut other_source = attempt.clone();
        other_source.source.identity = ExecutionSourceIdentity::QueueMessage { message_id: "different-source".into() };
        assert!(!quarantined_unstarted_claim_is_closed(tx, &other_source, &tables)?);
        let mut independent = RootCollector::default();
        independent.reference("attempt", "closed-claim");
        expand_episode_root_refs(tx, "agent-a", &mut independent, Some(&tables))?;
        assert!(independent.roots.record_digests.contains_key("attempt:closed-claim"),
            "an independent live reference cannot be dropped");
        tx.execute("UPDATE queue_entries SET status='queued',payload_json=json_set(payload_json,'$.status','queued') WHERE message_id='quarantined-source'", [])?;
        assert!(!quarantined_unstarted_claim_is_closed(tx, &attempt, &tables)?, "live input must keep its attempt");
        Ok(())
    }).unwrap();
}

#[test]
fn continuity_queue_truncates_only_new_out_of_bound_refs() {
    let mut collector = RootCollector {
        current_depth: CONTINUITY_MAX_REF_DEPTH,
        ..Default::default()
    };
    collector.reference("message", "at-limit");
    assert!(collector.references.first_truncated.is_none());
    collector.current_depth += 1;
    collector.reference("message", "at-limit");
    assert!(collector.references.first_truncated.is_none());
    collector.source_ref("episode:outside-limit");
    assert_eq!(
        collector.references.first_truncated,
        Some((
            "episode".into(),
            "outside-limit".into(),
            CONTINUITY_MAX_REF_DEPTH + 1
        ))
    );
    collector.source_ref("work_item:outside-limit");
    assert_eq!(collector.references.pending.len(), 1);
    assert!(collector.roots.source_refs.is_empty());
    assert!(collector.roots.work_item_ids.is_empty());
    collector.current_depth = 0;
    collector.source_ref("episode:outside-limit");
    collector.source_ref("work_item:outside-limit");
    assert_eq!(collector.references.pending.len(), 3);
    assert!(collector
        .roots
        .source_refs
        .contains("episode:outside-limit"));
    assert!(collector
        .roots
        .source_refs
        .contains("work_item:outside-limit"));
    assert!(collector.roots.work_item_ids.contains("outside-limit"));
}

#[test]
fn mandatory_closure_does_not_reject_cumulative_history() {
    let mut collector = RootCollector::default();
    collector.payload_bytes = CONTINUITY_MAX_PAYLOAD_BYTES;
    collector.digest("message", "must-keep", "x").unwrap();
    assert_eq!(collector.payload_bytes, CONTINUITY_MAX_PAYLOAD_BYTES + 1);
    assert!(collector
        .roots
        .record_digests
        .contains_key("message:must-keep"));
    for index in 0..=CONTINUITY_MAX_RECORDS {
        let id = format!("history-{index}");
        collector.reference("message", &id);
        collector.digest("message", &id, "history").unwrap();
    }
    assert!(collector.roots.record_digests.len() > CONTINUITY_MAX_RECORDS);
    assert!(collector.references.pending.len() > CONTINUITY_MAX_RECORDS);
}
#[test]
fn upgrade_missing_historical_table_freezes_absence_without_late_adoption() {
    let mut connection = Connection::open_in_memory().unwrap();
    ensure_migration_table(&connection).unwrap();
    let migration = MIGRATIONS
        .iter()
        .find(|migration| migration.name == "explicit_episode_continuity")
        .unwrap();
    for predecessor in MIGRATIONS
        .iter()
        .filter(|predecessor| predecessor.version < migration.version)
    {
        apply_migration(&mut connection, predecessor).unwrap();
    }
    {
        let tx = connection.transaction().unwrap();
        upsert_agent_identity_tx(&tx, &identity("agent-a")).unwrap();
        let mut original = state("agent-a");
        original.current_turn_id = Some("late-turn".into());
        upsert_agent_state_tx(&tx, &original).unwrap();
        import_complete(&tx);
        tx.execute_batch("DROP TABLE turn_records").unwrap();
        tx.commit().unwrap();
    }
    apply_migration(&mut connection, migration).unwrap();
    let original: (String, String) = connection.query_row(
        "SELECT roots_json,candidate_payloads_json FROM episode_continuity_seeds WHERE agent_id='agent-a'",
        [], |row|Ok((row.get(0)?,row.get(1)?)),
    ).unwrap();
    let roots: EpisodeContinuityRoots = serde_json::from_str(&original.0).unwrap();
    assert!(roots.unavailable_refs.contains("turn:late-turn"));
    assert!(
        collect_live_episode_roots(&connection, "agent-a").is_err(),
        "normal root preparation must not inherit upgrade-only missing-table tolerance"
    );
    {
        let tx = connection.transaction().unwrap();
        tx.execute_batch(
            MIGRATIONS
                .iter()
                .find(|migration| migration.version == 8)
                .unwrap()
                .sql,
        )
        .unwrap();
        let turn = TurnRecord::new("agent-a", "late-turn", 1);
        tx.execute("INSERT INTO turn_records(turn_id,turn_index,agent_id,created_at,payload_json) VALUES(?1,?2,?3,?4,?5)",
            params![turn.turn_id, i64::try_from(turn.turn_index).unwrap(), turn.agent_id, turn.created_at.to_rfc3339(), serde_json::to_string(&turn).unwrap()]).unwrap();
        insert_episode(&tx, &episode("agent-a", "late-episode", 1, None));
        capture_episode_continuity_upgrade_tx(&tx, time()).unwrap();
        tx.commit().unwrap();
    }
    let after: (String, String) = connection.query_row(
        "SELECT roots_json,candidate_payloads_json FROM episode_continuity_seeds WHERE agent_id='agent-a'",
        [], |row|Ok((row.get(0)?,row.get(1)?)),
    ).unwrap();
    assert_eq!(after, original);
    let membership: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM episode_continuity_members WHERE episode_id='late-episode'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(membership, 0);
    let loaded = load_episode_memory_snapshot_in(&connection, &scope("agent-a", 1), 12, None)
        .unwrap()
        .require_current()
        .unwrap();
    assert!(loaded.episodes.is_empty());
}

#[test]
fn upgrade_existing_malformed_canonical_payload_still_rolls_back_fixed_boundary() {
    let mut connection = Connection::open_in_memory().unwrap();
    ensure_migration_table(&connection).unwrap();
    let migration = MIGRATIONS
        .iter()
        .find(|migration| migration.name == "explicit_episode_continuity")
        .unwrap();
    for predecessor in MIGRATIONS
        .iter()
        .filter(|predecessor| predecessor.version < migration.version)
    {
        apply_migration(&mut connection, predecessor).unwrap();
    }
    let before = crate::runtime_db::migrations::current_schema_version(&connection).unwrap();
    connection.execute("INSERT INTO agent_states(agent_id,status,updated_at,payload_json) VALUES('broken','stopped',?1,'{}')", [time().to_rfc3339()]).unwrap();
    let error = apply_migration(&mut connection, migration).unwrap_err();
    assert!(format!("{error:#}").contains("decoding agent state payload"));
    assert_eq!(
        crate::runtime_db::migrations::current_schema_version(&connection).unwrap(),
        before
    );
    let boundary: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM runtime_metadata WHERE key=?1",
            [UPGRADE_BOUNDARY_KEY],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(boundary, 0);
    let seeds_table:bool=connection.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='episode_continuity_seeds')",[],|row|row.get(0)).unwrap();
    assert!(!seeds_table);
}

fn work_checkpoint(fixture: &Fixture, phase: &str) -> work_checkpoint::WorkContinuityCheckpoint {
    fixture
        .db
        .transaction(|tx| {
            let seed: String = tx.query_row(
                "SELECT seed_id FROM episode_continuity_seeds WHERE agent_id='agent-a'",
                [],
                |row| row.get(0),
            )?;
            work_checkpoint::load(tx, &seed, phase)
        })
        .unwrap()
}

#[test]
fn fixed_work_checkpoint_keeps_latest_nonempty_result_without_expanding_episode_owner() {
    let fixture = Fixture::legacy(|tx| {
        upsert_agent_identity_tx(tx, &identity("agent-a")).unwrap();
        upsert_agent_state_tx(tx, &state("agent-a")).unwrap();
        let mut work = WorkItemRecord::new("agent-a", "closed owner", WorkItemState::Completed);
        work.id = "completed-owner".into();
        work.created_at = time();
        work.updated_at = time();
        insert_work(tx, &work);
        let mut source = MessageEnvelope::new(
            "agent-a",
            crate::types::MessageKind::OperatorPrompt,
            crate::types::MessageOrigin::Operator {
                actor_id: None,
                actor_display_name: None,
            },
            crate::types::AuthorityClass::OperatorInstruction,
            crate::types::Priority::Normal,
            crate::types::MessageBody::Text {
                text: "completion source".into(),
            },
        );
        source.id = "completion-source".into();
        source.created_at = time();
        let source = super::super::evidence::append_message_tx(tx, &source)
            .unwrap()
            .0;
        let mut transcript = crate::types::TranscriptEntry::new(
            "agent-a",
            crate::types::TranscriptEntryKind::IncomingMessage,
            None,
            Some(source.id),
            serde_json::json!({"text":"completion source"}),
        );
        transcript.id = "completion-transcript".into();
        transcript.created_at = time();
        let transcript = super::super::evidence::append_transcript_entry_tx(tx, &transcript)
            .unwrap()
            .0;
        for (id, kind, text, offset) in [
            ("result-a", crate::types::BriefKind::Result, "older tie", 1),
            ("result-b", crate::types::BriefKind::Result, "newer tie", 1),
            ("result-z", crate::types::BriefKind::Result, "", 2),
            (
                "failure-z",
                crate::types::BriefKind::Failure,
                "later failure",
                3,
            ),
        ] {
            let mut brief = BriefRecord::new("agent-a", kind, text, None, None);
            brief.id = id.into();
            brief.work_item_id = Some(work.id.clone());
            brief.created_at = time() + chrono::Duration::seconds(offset);
            brief.content_source = crate::types::BriefContentSource::TranscriptEntry {
                entry_id: transcript.id.clone(),
                relation: Default::default(),
            };
            super::super::evidence::insert_brief_evidence_tx(tx, &brief).unwrap();
        }
        insert_episode(
            tx,
            &episode("agent-a", "old-completed-owner-episode", 1, Some(&work.id)),
        );
        for index in 2..=20 {
            insert_episode(
                tx,
                &episode("agent-a", &format!("recent-{index}"), index, None),
            );
        }
        import_complete(tx);
    });
    let checkpoint = work_checkpoint(&fixture, "upgrade");
    let result = checkpoint
        .latest_results
        .get("completed-owner")
        .unwrap()
        .as_ref()
        .unwrap();
    assert_eq!(result.brief_id, "result-b");
    assert_eq!(
        result.transcript_entry_id.as_deref(),
        Some("completion-transcript")
    );
    assert_eq!(
        result.source_message_id.as_deref(),
        Some("completion-source")
    );
    fixture.db.transaction(|tx| {
        let payload: String = tx.query_row("SELECT roots_json FROM episode_continuity_seeds WHERE agent_id='agent-a'", [], |row|row.get(0))?;
        let roots: EpisodeContinuityRoots = serde_json::from_str(&payload)?;
        assert!(!roots.work_item_ids.contains("completed-owner"));
        assert!(roots.record_digests.contains_key("brief:result-b"));
        assert!(roots.record_digests.contains_key("transcript:completion-transcript"));
        let adopted: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM episode_continuity_members WHERE episode_id='old-completed-owner-episode')", [], |row|row.get(0))?;
        assert!(!adopted, "D4 optional Work back-edges cannot grant D1 live-owner Episodes");
        let mut late = BriefRecord::new("agent-a", crate::types::BriefKind::Result, "late unqualified result", None, None);
        late.id = "late-result".into();
        late.work_item_id = Some("completed-owner".into());
        late.created_at = time() + chrono::Duration::days(1);
        super::super::evidence::insert_brief_evidence_tx(tx, &late)?;
        capture_episode_continuity_upgrade_tx(tx, time())?;
        Ok(())
    }).unwrap();
    assert_eq!(work_checkpoint(&fixture, "upgrade"), checkpoint);
}

#[test]
fn fixed_work_checkpoint_bounds_nonopen_tail_but_keeps_live_and_frame_endpoints() {
    let fixture = Fixture::legacy(|tx| {
        upsert_agent_identity_tx(tx, &identity("agent-a")).unwrap();
        upsert_agent_state_tx(tx, &state("agent-a")).unwrap();
        for index in 0..130 {
            let mut work =
                WorkItemRecord::new("agent-a", "closed history", WorkItemState::Completed);
            work.id = format!("work-{index:03}");
            work.created_at = time();
            work.updated_at = time();
            insert_work(tx, &work);
        }
        let mut completing =
            WorkItemRecord::new("agent-a", "still completing", WorkItemState::Completing);
        completing.id = "old-completing".into();
        completing.created_at = time() - chrono::Duration::days(1);
        completing.updated_at = completing.created_at;
        insert_work(tx, &completing);
        let mut frame = WorkItemContinuationFrame::new_on_completed(
            "agent-a",
            "work-129",
            &completing.id,
            None,
        );
        frame.id = "active-frame".into();
        frame.created_at = time();
        frame.updated_at = time();
        super::super::repositories::upsert_work_item_continuation_tx(tx, &frame).unwrap();
        import_complete(tx);
    });
    let checkpoint = work_checkpoint(&fixture, "upgrade");
    let window = checkpoint.nonopen.as_ref().unwrap();
    assert_eq!(window.work_item_ids.len(), 128);
    assert!(!window.is_exhaustive);
    assert_eq!(
        window.work_item_ids.first().map(String::as_str),
        Some("work-000")
    );
    assert_eq!(
        window.work_item_ids.last().map(String::as_str),
        Some("work-127")
    );
    for key in [
        "work_item:old-completing",
        "work_item:work-129",
        "continuation:active-frame",
    ] {
        assert!(checkpoint.record_digests.contains_key(key), "{key}");
    }
    assert_eq!(checkpoint.latest_results.get("old-completing"), Some(&None));
    assert_eq!(checkpoint.latest_results.get("work-129"), Some(&None));
}

#[test]
fn fixed_work_completion_records_optional_absence_but_never_foreign_or_pruned_none() {
    let fixture = Fixture::legacy(|tx| {
        upsert_agent_identity_tx(tx, &identity("agent-a")).unwrap();
        upsert_agent_state_tx(tx, &state("agent-a")).unwrap();
        import_complete(tx);
    });
    fixture
        .db
        .transaction(|tx| {
            let mut work = WorkItemRecord::new(
                "agent-a",
                "dangling optional completion",
                WorkItemState::Completed,
            );
            work.id = "optional-absent-work".into();
            work.created_at = time();
            work.updated_at = time();
            insert_work(tx, &work);
            let mut brief = BriefRecord::new(
                "agent-a",
                crate::types::BriefKind::Result,
                "kept completion",
                None,
                None,
            );
            brief.id = "optional-absent-brief".into();
            brief.work_item_id = Some(work.id.clone());
            brief.content_source = crate::types::BriefContentSource::TranscriptEntry {
                entry_id: "optional-source".into(),
                relation: Default::default(),
            };
            super::super::evidence::insert_brief_evidence_tx(tx, &brief)?;
            Ok(())
        })
        .unwrap();
    fixture.db.transaction(|tx| {
        let (checkpoint, inputs) = work_checkpoint::capture(tx, "agent-a", None, &EpisodeContinuityRoots::default(), 0, true)?;
        let head = checkpoint.latest_results["optional-absent-work"].as_ref().unwrap();
        assert_eq!(head.transcript_entry_id, None);
        let observation = &checkpoint.completion_sources["optional-absent-brief"];
        assert_eq!(observation.transcript.as_ref().unwrap().availability, work_checkpoint::CompletionSourceAvailability::GlobalAbsent);
        assert!(checkpoint.unavailable_refs.contains("transcript:optional-source"));
        assert!(inputs.contains_key("brief:optional-absent-brief"));
        let mut foreign = crate::types::TranscriptEntry::new("agent-other", crate::types::TranscriptEntryKind::AssistantRound, None, None, serde_json::json!({"text":"foreign"}));
        foreign.id = "optional-source".into();
        super::super::evidence::append_transcript_entry_tx(tx, &foreign)?;
        let error = work_checkpoint::capture(tx, "agent-a", None, &EpisodeContinuityRoots::default(), 0, true).unwrap_err();
        assert!(format!("{error:#}").contains("scope/key mismatch"));
        tx.execute("DELETE FROM transcript_entries WHERE evidence_id='optional-source'", [])?;
        tx.execute("INSERT INTO input_evidence_prune_tombstones(agent_id,identity_incarnation,family,record_id,prune_revision) VALUES('agent-other',1,'transcript','optional-source',1)", [])?;
        let error = work_checkpoint::capture(tx, "agent-a", None, &EpisodeContinuityRoots::default(), 0, true).unwrap_err();
        assert!(format!("{error:#}").contains("Work completion source is pruned"));
        Ok(())
    }).unwrap();
}

// These fixtures intentionally stop before the conditional normalized backfill.
fn insert_wait_v81(tx: &Transaction<'_>, wait: &WaitConditionRecord) {
    let stamp = |at: DateTime<Utc>| at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    tx.execute(
        "INSERT INTO wait_conditions (
            wait_condition_id,agent_id,work_item_id,status,kind,source,subject_ref,
            waiting_for,created_at,updated_at,expires_at,resolved_at,cancelled_at,
            last_turn_id,trigger_message_id,triggered_at,payload_json
         ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17)",
        params![
            wait.id,
            wait.agent_id,
            wait.work_item_id,
            serde_json::to_value(&wait.status)
                .unwrap()
                .as_str()
                .unwrap(),
            serde_json::to_value(&wait.kind).unwrap().as_str().unwrap(),
            wait.source,
            wait.subject_ref,
            wait.waiting_for,
            stamp(wait.created_at),
            stamp(wait.updated_at),
            wait.expires_at.map(stamp),
            wait.resolved_at.map(stamp),
            wait.cancelled_at.map(stamp),
            wait.turn_id,
            wait.trigger_message_id(),
            wait.triggered_at().map(stamp),
            serde_json::to_string(wait).unwrap()
        ],
    )
    .unwrap();
}

#[test]
fn fixed_work_checkpoint_includes_complete_current_turn_wait_relation() {
    let fixture = Fixture::legacy(|tx| {
        upsert_agent_identity_tx(tx, &identity("agent-a")).unwrap();
        let mut current = state("agent-a");
        current.current_turn_id = Some("current-wait-turn".into());
        upsert_agent_state_tx(tx, &current).unwrap();
        for (id, status, turn) in [
            ("wait-resolved", "resolved", "current-wait-turn"),
            ("wait-cancelled", "cancelled", "current-wait-turn"),
            ("wait-unrelated", "resolved", "other-turn"),
        ] {
            let wait: WaitConditionRecord = serde_json::from_value(serde_json::json!({
                "id":id,"agent_id":"agent-a","status":status,"kind":"operator",
                "waiting_for":"operator","wake_sources":[],"created_at":time(),
                "updated_at":time(),"turn_id":turn
            }))
            .unwrap();
            insert_wait_v81(tx, &wait);
        }
        import_complete(tx);
    });
    let checkpoint = work_checkpoint(&fixture, "upgrade");
    assert_eq!(
        checkpoint.turn_wait_keys["current-wait-turn"],
        BTreeSet::from(["wait-resolved".into(), "wait-cancelled".into()])
    );
    assert!(checkpoint.record_digests.contains_key("wait:wait-resolved"));
    assert!(checkpoint
        .record_digests
        .contains_key("wait:wait-cancelled"));
    assert!(!checkpoint
        .record_digests
        .contains_key("wait:wait-unrelated"));
}

#[test]
fn absent_work_manifest_is_not_observed_no_result_and_history_bytes_do_not_reject_capture() {
    let fixture = Fixture::legacy(|tx| {
        upsert_agent_identity_tx(tx, &identity("agent-a")).unwrap();
        upsert_agent_state_tx(tx, &state("agent-a")).unwrap();
        let mut work = WorkItemRecord::new("agent-a", "body budget", WorkItemState::Completed);
        work.id = "budget-work".into();
        work.created_at = time();
        work.updated_at = time();
        insert_work(tx, &work);
        import_complete(tx);
    });
    fixture
        .db
        .transaction(|tx| {
            work_checkpoint::capture(
                tx,
                "agent-a",
                None,
                &EpisodeContinuityRoots::default(),
                CONTINUITY_MAX_PAYLOAD_BYTES,
                true,
            )?;
            let (seed, payload): (String, String) = tx.query_row(
                "SELECT seed_id,roots_json FROM episode_continuity_seeds WHERE agent_id='agent-a'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            let mut old: serde_json::Value = serde_json::from_str(&payload)?;
            old.as_object_mut()
                .unwrap()
                .remove("work_domain_checkpoint");
            tx.execute(
                "UPDATE episode_continuity_seeds SET roots_json=?1 WHERE seed_id=?2",
                params![serde_json::to_string(&old)?, seed],
            )?;
            let error = work_checkpoint::load(tx, &seed, "upgrade").unwrap_err();
            assert!(matches!(
                error.downcast_ref::<work_checkpoint::WorkCheckpointReadError>(),
                Some(work_checkpoint::WorkCheckpointReadError::Missing { .. })
            ));
            Ok(())
        })
        .unwrap();
}
