use super::*;
use crate::{
    runtime_db::{
        evidence::{
            append_message_tx, append_transcript_entry_tx, insert_tool_evidence_tx,
            upsert_agent_identity_tx, upsert_agent_state_tx,
        },
        migrations::{apply_migration, ensure_migration_table, MIGRATIONS},
        repositories::upsert_turn_record_tx,
        RuntimeDb,
    },
    types::{
        AgentKind, AgentOwnership, AgentProfilePreset, AgentState, AgentVisibility, AuthorityClass,
        MessageBody, MessageKind, MessageOrigin, Priority, ToolExecutionStatus,
        TranscriptEntryKind, WorkItemRecord, WorkItemState,
    },
};
use rusqlite::Connection;

#[path = "input_evidence_claim_successor_tests.rs"]
mod claim_successor_tests;
#[path = "input_evidence_provider_replay_tests.rs"]
mod provider_replay_tests;
#[path = "input_evidence_recent_tools_window_tests.rs"]
mod recent_tools_window_tests;
#[path = "input_evidence_turn_transcript_tests.rs"]
mod turn_transcript_tests;
#[path = "input_evidence_v113_work_execution_tests.rs"]
mod v113_work_execution_tests;

#[path = "input_evidence_turn_terminalization_tests.rs"]
mod turn_terminalization_tests;

#[path = "input_evidence_v124_repair_tests.rs"]
mod v124_repair_tests;

#[path = "input_prepare_attribution_tests.rs"]
mod prepare_attribution_tests;

fn time() -> DateTime<Utc> {
    "2026-10-12T00:00:00Z".parse().unwrap()
}
fn scope() -> InputEvidenceScope {
    InputEvidenceScope {
        agent_id: "agent-a".into(),
        identity_incarnation: 1,
    }
}

#[test]
fn upgraded_database_uses_canonical_input_after_retired_objects_are_removed() -> Result<()> {
    use crate::{
        domain::execution_protocol::{ConversationOutcome, ExecutionOutcome},
        runtime::{
            input_evidence_budget::InputEvidenceBudgetLedger,
            resident_input_evidence::{InputQueryRead, InputQuerySelection},
        },
        runtime_db::{
            repositories::upsert_queue_entry_tx,
            transitions::{QueueMutation, QueueOperation, QueueTransitionCommand},
        },
        types::{
            QueueEntryRecord, QueueEntryStatus, TurnTerminalKind, TurnTerminalSummary,
            TurnTriggerSummary,
        },
    };

    fn write_tool(
        db: &RuntimeDb,
        ledger: &InputEvidenceBudgetLedger,
        record: &ToolExecutionRecord,
    ) -> Result<()> {
        db.transaction(|tx| {
            let proof = native_birth::NativeInputWriteProof::prepare_tx(
                tx,
                &scope(),
                ledger,
                native_birth::original_material_limits(ledger)?,
                None,
                |visit| visit(Family::ToolExecution, &record.id),
            )?
            .context("missing native birth proof")?;
            insert_tool_evidence_tx(tx, record)?;
            let mut delta = register_committed_input_evidence_tx(
                tx,
                &scope(),
                &[CanonicalInputEvidence::ToolExecution(record.clone())],
            )?;
            proof.finish_delta_tx(tx, &mut delta, ledger, None)
        })
    }

    let directory = tempfile::tempdir()?;
    let path = directory.path().join("runtime.sqlite");
    let lock = directory.path().join("runtime.lock");
    let (historical_message, historical_turn, historical_attempt, historical_outcome) = {
        let mut connection = Connection::open(&path)?;
        // Write the original records before the migrations that freeze legacy
        // membership. Do not populate either ownership projection by hand.
        seed_schema_through(&mut connection, 89)?;
        let historical = {
            let tx = connection.transaction()?;
            upsert_agent_identity_tx(&tx, &identity())?;
            upsert_agent_state_tx(&tx, &AgentState::new("agent-a"))?;
            let mut source = message("historical-inbox");
            let mut turn = TurnRecord::new("agent-a", "historical-turn", 1);
            source.created_at = time() - chrono::Duration::seconds(1);
            source.turn_id = Some(turn.turn_id.clone());
            let (source, _) = append_message_tx(&tx, &source)?;
            turn.created_at = source.created_at;
            turn.input_message_ids.push(source.id.clone());
            turn.trigger = Some(TurnTriggerSummary::from_message(&source));
            turn.terminal = Some(TurnTerminalSummary {
                kind: TurnTerminalKind::Interrupted,
                reason: Some("historical interruption".into()),
                no_brief_reason: None,
                completed_at: source.created_at,
                duration_ms: 0,
            });
            upsert_turn_record_tx(&tx, &turn)?;
            upsert_queue_entry_tx(
                &tx,
                &QueueEntryRecord {
                    message_id: source.id.clone(),
                    agent_id: source.agent_id.clone(),
                    priority: source.priority.clone(),
                    status: QueueEntryStatus::Interrupted,
                    created_at: source.created_at,
                    updated_at: source.created_at,
                },
            )?;
            let mut attempt =
                legacy_interrupted_attempt(&source, "historical-attempt", &turn.turn_id);
            let outcome = ExecutionOutcomeRecord {
                outcome_id: "historical-outcome".into(),
                attempt_id: attempt.attempt_id.clone(),
                outcome: ExecutionOutcome::Conversation(ConversationOutcome::Interrupted {
                    reason: "historical interruption".into(),
                }),
                created_at: source.created_at.to_rfc3339(),
            };
            attempt.terminal_outcome_id = Some(outcome.outcome_id.clone());
            attempt.terminal_at = Some(outcome.created_at.clone());
            store_attempt(&tx, &attempt)?;
            tx.execute(
                "INSERT INTO execution_protocol_outcomes(agent_id,outcome_id,attempt_id,payload_json)
                 VALUES(?1,?2,?3,?4)",
                params![
                    attempt.agent_id,
                    outcome.outcome_id,
                    outcome.attempt_id,
                    serde_json::to_string(&outcome)?,
                ],
            )?;
            tx.commit()?;
            (source, turn, attempt, outcome)
        };
        for migration in MIGRATIONS
            .iter()
            .filter(|m| (90..=129).contains(&m.version))
        {
            apply_migration(&mut connection, migration)?;
        }
        for (family, id) in [
            ("message", &historical.0.id),
            ("turn", &historical.1.turn_id),
            ("attempt", &historical.2.attempt_id),
            ("outcome", &historical.3.outcome_id),
        ] {
            assert!(
                connection.query_row(
                    "SELECT EXISTS(
                        SELECT 1 FROM input_evidence_seed_membership m
                        JOIN agent_episode_continuity b ON b.seed_id=m.seed_id
                        WHERE b.agent_id='agent-a' AND b.identity_incarnation=1
                          AND m.capture_phase='upgrade' AND m.family=?1 AND m.record_id=?2
                    )",
                    params![family, id],
                    |row| row.get::<_, bool>(0),
                )?,
                "missing v129 fixed member {family}:{id}"
            );
        }
        historical
    };
    let db = RuntimeDb::open_and_migrate(&path, &lock)?;
    // Drop only on this disposable, fully migrated fixture.
    db.transaction(|tx| {
        tx.execute_batch(
            "DROP VIEW input_evidence_seed_membership;
             DROP TABLE input_evidence_current;
             DROP TABLE input_evidence_seed_recovery_current;
             DROP TABLE input_evidence_eligibility;
             DROP TABLE input_evidence_captures;
             DROP TABLE input_evidence_execution_seed_source_recovery;
             DROP TABLE input_evidence_execution_current_sources;
             DROP TABLE input_evidence_execution_seed_sources;
             DROP TABLE input_evidence_execution_current_work;
             DROP TABLE input_evidence_execution_seed_work;
             DROP TABLE input_evidence_seed_attempt_turns;
             DROP TABLE input_query_birth_members;
             DROP TABLE input_query_birth_cursors;",
        )?;
        Ok(())
    })?;
    let operator = message("canonical-inbox");
    let mut turn = TurnRecord::new("agent-a", "canonical-turn", 2);
    turn.created_at = time();
    let mut tool = tool();
    tool.output = serde_json::json!({});
    let mut transcript = TranscriptEntry::new(
        "agent-a",
        TranscriptEntryKind::IncomingMessage,
        None,
        None,
        serde_json::json!({"body":"transcript"}),
    );
    transcript.created_at = time();
    let mut brief = BriefRecord::new("agent-a", crate::types::BriefKind::Ack, "ack", None, None);
    brief.turn_id = Some(turn.turn_id.clone());
    db.transitions_in_scope(&scope())
        .commit_queue(&QueueTransitionCommand {
            agent_id: scope().agent_id,
            operation: QueueOperation::Admit,
            mutation: QueueMutation::Upsert(QueueEntryRecord {
                message_id: operator.id.clone(),
                agent_id: operator.agent_id.clone(),
                priority: operator.priority.clone(),
                status: QueueEntryStatus::Queued,
                created_at: operator.created_at,
                updated_at: operator.created_at,
            }),
            scheduler_claim_work_item: None,
            agent_state: None,
            message_evidence: vec![operator.clone()],
            transcript_entries: vec![transcript.clone()],
            turn_record: Some(turn.clone()),
            audit_events: vec![crate::types::brief_created_event_for(&brief)?],
            notify_scheduler: false,
            fault: None,
            brief_evidence: vec![brief.clone()],
        })?;
    let ledger = InputEvidenceBudgetLedger::new(Default::default())?;
    write_tool(&db, &ledger, &tool)?;
    let cases = [
        (
            InputWindowSelector::TrustedOperator,
            Key::new(Family::Message, &operator.id),
        ),
        (
            InputWindowSelector::GlobalTurns,
            Key::new(Family::Turn, &turn.turn_id),
        ),
        (
            InputWindowSelector::RecentTools,
            Key::new(Family::ToolExecution, &tool.id),
        ),
        (
            InputWindowSelector::RecentBriefs,
            Key::new(Family::Brief, &brief.id),
        ),
        (
            InputWindowSelector::RecentTranscript,
            Key::new(Family::Transcript, &transcript.id),
        ),
    ];
    drop(db);
    let reopened = RuntimeDb::open_and_migrate(path, lock)?;
    let recovery = reopened.recover_interrupted_runtime_state_at_startup()?;
    assert_eq!(recovery.daemon_restart_turns, 1);
    let historical_key = Key::new(Family::Message, &historical_message.id);
    let history = current(reopened.transaction(|tx| {
        load_input_evidence_snapshot_tx(
            tx,
            &scope(),
            &request(InputWindowSelector::TrustedOperator, 2),
        )
    })?)
    .resident
    .capture()?;
    let historical_record = history
        .lookup(&historical_key)?
        .context("missing historical operator input after DROP and reopen")?;
    let PreparedInputEvidence::Message(source) = &historical_record.record else {
        panic!("historical operator input has the wrong family");
    };
    assert_eq!(source.body, historical_message.body);

    let mut recovery_policy = request(InputWindowSelector::TrustedOperator, 0);
    recovery_policy.windows.clear();
    recovery_policy.mandatory_roots.insert(historical_key);
    recovery_policy
        .interrupted_sources
        .insert(historical_message.id.clone());
    let historical_recovery = current(
        reopened
            .transaction(|tx| load_input_evidence_snapshot_tx(tx, &scope(), &recovery_policy))?,
    )
    .resident
    .capture_for_request(&recovery_policy)?;
    assert_eq!(
        historical_recovery.execution_predecessor_candidates(source, &historical_turn.turn_id)?,
        vec![&historical_attempt],
    );
    assert_eq!(
        historical_recovery
            .lookup(&Key::new(Family::Outcome, &historical_outcome.outcome_id))?
            .context("missing historical interruption outcome after DROP and reopen")?
            .record,
        PreparedInputEvidence::Outcome(historical_outcome),
    );
    for (selector, key) in cases {
        let policy = request(selector, 1);
        let snapshot = current(
            reopened.transaction(|tx| load_input_evidence_snapshot_tx(tx, &scope(), &policy))?,
        );
        let resident = snapshot.resident.capture()?;
        assert!(resident.lookup(&key)?.is_some(), "{key:?}");
        reopened.transaction(|tx| {
            let successor = InputEvidenceScope {
                identity_incarnation: 2,
                ..scope()
            };
            assert!(canonical_input::revision_on(tx, &successor, &key)?.is_none());
            Ok(())
        })?;
    }

    let now = time() + chrono::Duration::days(60);
    let deletion = crate::runtime_db::turn_content_deletion::delete_turn_content(
        &reopened,
        "agent-a",
        &turn.turn_id,
        None,
        now,
    )?
    .map_err(|error| anyhow::anyhow!("{error:?}"))?;
    assert!(deletion.removed_evidence >= 1);
    reopened.transaction(|tx| {
        let brief = Key::new(Family::Brief, &brief.id);
        assert!(canonical_input::revision_on(tx, &scope(), &brief)?.is_none());
        assert!(canonical_input::prune_revision_on(tx, &scope(), &brief)?.is_some());
        Ok(())
    })?;

    let keep = ToolExecutionRecord {
        id: "tool-retention-floor".into(),
        created_at: now,
        ..tool.clone()
    };
    reopened.transaction(|tx| {
        insert_tool_evidence_tx(tx, &keep)?;
        register_committed_input_evidence_tx(
            tx,
            &scope(),
            &[CanonicalInputEvidence::ToolExecution(keep.clone())],
        )?;
        Ok(())
    })?;
    let policy = crate::runtime_db::retention::RuntimeDbRetentionPolicy {
        enabled: true,
        tool_executions_days: 1,
        tool_executions_min_rows: 1,
        transcript_entries_days: 1,
        transcript_entries_min_rows: 1,
        ..Default::default()
    };
    let scopes = reopened.retention_input_scopes(policy.clone(), now)?;
    let committed = reopened.commit_retention_pass_in_scopes(policy, now, &scopes)?;
    let key = Key::new(Family::ToolExecution, &tool.id);
    assert!(committed.input_deltas.iter().any(|(owner, delta)| {
        owner == &scope() && delta.removals.iter().any(|removal| removal.key == key)
    }));
    reopened.transaction(|tx| {
        assert!(canonical_input::revision_on(tx, &scope(), &key)?.is_none());
        assert_eq!(
            canonical_input::prune_revision_on(tx, &scope(), &key)?,
            Some(2)
        );
        Ok(())
    })?;
    assert!(reopened
        .transaction(|tx| {
            insert_tool_evidence_tx(tx, &tool)?;
            register_committed_input_evidence_tx(
                tx,
                &scope(),
                &[CanonicalInputEvidence::ToolExecution(tool.clone())],
            )
        })
        .is_err());
    let cold_read = || {
        let mut policy = request(InputWindowSelector::RecentTools, 1);
        policy.query = Some(InputQueryRead {
            selection: InputQuerySelection {
                birth_after: Some(0),
                ..Default::default()
            },
            ledger: ledger.clone(),
        });
        reopened.transaction(|tx| prepare_input_evidence_snapshot_tx(tx, &scope(), &policy))
    };
    let after_prune = current(cold_read()?);
    let coverage = after_prune.resident.query_coverage()?;
    assert_eq!(coverage.birth_cursor, 1);
    assert!(coverage.born.is_empty());
    let mut incomplete = coverage.clone();
    incomplete.birth_cursor += 1;
    assert!(incomplete.validate().is_err(), "a live advance cannot skip");
    drop(after_prune);

    let successor = ToolExecutionRecord {
        id: "tool-after-prune".into(),
        created_at: now,
        ..tool
    };
    write_tool(&reopened, &ledger, &successor)?;
    let after_write = current(cold_read()?);
    let coverage = after_write.resident.query_coverage()?;
    assert_eq!(coverage.birth_cursor, 2);
    assert_eq!(
        coverage.born,
        [(2, Key::new(Family::ToolExecution, &successor.id))].into()
    );
    Ok(())
}

#[test]
fn recent_transcript_canonical_window_excludes_other_generations_and_bounds_work() -> Result<()> {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let mut connection = Connection::open_in_memory()?;
    ensure_migration_table(&connection)?;
    for migration in MIGRATIONS {
        apply_migration(&mut connection, migration)?;
    }
    let tx = connection.transaction()?;
    tx.execute_batch(
        "WITH RECURSIVE history(seq) AS (
           VALUES(1) UNION ALL SELECT seq+1 FROM history WHERE seq<50000
         )
         INSERT INTO transcript_entries(evidence_id,agent_id,transcript_seq,created_at,kind,payload_json)
         SELECT printf('unqualified-%05d',seq),'agent-a',60000+seq,'2026-10-14','text','{}' FROM history;
         WITH RECURSIVE history(seq) AS (
           VALUES(1) UNION ALL SELECT seq+1 FROM history WHERE seq<50000
         )
         INSERT INTO transcript_entries(evidence_id,agent_id,transcript_seq,created_at,kind,payload_json,
                                        identity_incarnation,input_evidence_revision)
         SELECT printf('old-%05d',seq),'agent-a',seq,'2026-10-01','text','{}',1,1 FROM history;
         INSERT INTO transcript_entries(evidence_id,agent_id,transcript_seq,created_at,kind,payload_json,
                                        identity_incarnation,input_evidence_revision)
         VALUES
           ('legacy-a','agent-a',NULL,'2026-10-12','text','{}',1,1),
           ('legacy-b','agent-a',NULL,'2026-10-12','text','{}',1,1),
           ('legacy-z','agent-a',NULL,'2026-10-11','text','{}',1,1),
           ('current-head','agent-a',60000,'2026-10-13','text','{}',1,1),
           ('tombstone','agent-a',NULL,'2026-10-13','text','{}',1,1),
           ('other-incarnation','agent-a',NULL,'2026-10-13','text','{}',2,1),
           ('unqualified-head','agent-a',NULL,'2026-10-13','text','{}',NULL,NULL),
           ('foreign-agent','agent-b',NULL,'2026-10-13','text','{}',1,1);
         INSERT INTO input_evidence_prune_tombstones
           (agent_id,identity_incarnation,family,record_id,prune_revision)
         VALUES ('agent-a',1,'transcript','tombstone',2);",
    )?;
    tx.commit()?;

    let select = |connection: &mut Connection, seed: Option<&str>| -> Result<Vec<String>> {
        let tx = connection.transaction()?;
        Ok(qualified_window_keys(
            &tx,
            &scope(),
            &Binding {
                seed_id: seed.map(str::to_owned),
            },
            &InputWindowSelector::RecentTranscript,
            6,
        )?
        .into_iter()
        .map(|key| key.id)
        .collect())
    };
    let expected = [
        "legacy-a",
        "legacy-b",
        "legacy-z",
        "current-head",
        "old-50000",
        "old-49999",
    ];
    // Neither a large unqualified head nor a large qualified tail should be
    // scanned or sorted to choose six records.
    let ticks = Arc::new(AtomicUsize::new(0));
    connection.progress_handler(
        1_000,
        Some({
            let ticks = ticks.clone();
            move || {
                ticks.fetch_add(1, Ordering::Relaxed);
                false
            }
        }),
    );
    let result = select(&mut connection, Some("seed-a"));
    connection.progress_handler(0, None::<fn() -> bool>);
    assert_eq!(result?, expected);
    let ticks = ticks.load(Ordering::Relaxed);
    assert!(
        ticks < 10,
        "recent window used at least {} VM steps",
        ticks * 1_000
    );
    assert_eq!(select(&mut connection, None)?, expected);
    Ok(())
}

#[test]
fn request_root_union_borrows_duplicates_and_preserves_failed_material() -> Result<()> {
    use crate::{
        config::StateMemoryLimits, diagnostics::resource_io::ResourceReadMaterial,
        runtime::input_evidence_budget::InputEvidenceBudgetLedger,
    };
    let scope = scope();
    let ledger = InputEvidenceBudgetLedger::new(StateMemoryLimits::default())?;
    let phase = ResourceReadMaterial::with_test_limits(
        &ledger,
        &scope,
        (scope.agent_id.len() as u64 + 256) * 8,
        64,
    )?;
    let mut request = InputEvidenceLoadRequest {
        query: None,
        windows: Vec::new(),
        mandatory_roots: BTreeSet::from([Key::new(Family::Message, "pending")]),
        interrupted_sources: Default::default(),
        selected_completion_brief_ids: Default::default(),
        record_limit: 1024,
        byte_limit: 4 * 1024 * 1024,
    };
    let baseline = phase.finish()?;
    phase.read(|| {
        for _ in 0..100 {
            request.insert_admitted_root(Family::Message, "pending")?;
        }
        Ok(())
    })?;
    assert_eq!(phase.finish()?, baseline);
    assert_eq!(request.mandatory_roots.len(), 1);
    // The same ID in another family is a new key and still needs admission.
    assert!(phase
        .read(|| request.insert_admitted_root(Family::Turn, "pending"))
        .unwrap_err()
        .to_string()
        .contains("ResourceExhausted"));
    assert!(phase
        .read(|| request.insert_admitted_root(Family::Message, "pending"))
        .is_err());
    assert_eq!(request.mandatory_roots.len(), 1);
    Ok(())
}

#[test]
fn request_root_batch_admits_the_union_once_and_preserves_atomic_failure() -> Result<()> {
    use crate::{
        config::StateMemoryLimits,
        diagnostics::resource_io::{cloned_value_material, ResourceReadMaterial},
        runtime::input_evidence_budget::InputEvidenceBudgetLedger,
    };
    let scope = scope();
    let ledger = InputEvidenceBudgetLedger::new(StateMemoryLimits::default())?;
    let ids = (0..100)
        .map(|index| format!("pending-{index}"))
        .collect::<Vec<_>>();
    let roots = || ids.iter().map(|id| (Family::Message, id.as_str()));
    // The phase can admit one union, not one aggregate envelope per key.
    let per_key_records = ids
        .iter()
        .map(|id| {
            cloned_value_material(&(Family::Message, id.as_str())).map(|(_, count)| count * 8)
        })
        .collect::<Result<Vec<_>>>()?
        .iter()
        .sum::<usize>();
    assert!(per_key_records > 8192);
    for short in [false, true] {
        let phase = ResourceReadMaterial::with_test_limits(
            &ledger,
            &scope,
            1024 * 1024,
            if short { 64 } else { 8192 },
        )?;
        let mut request = InputEvidenceLoadRequest {
            query: None,
            windows: Vec::new(),
            mandatory_roots: BTreeSet::new(),
            interrupted_sources: BTreeSet::new(),
            selected_completion_brief_ids: BTreeSet::new(),
            record_limit: 1024,
            byte_limit: 4 * 1024 * 1024,
        };
        if short {
            assert!(phase.read(|| request.extend_admitted_roots(roots)).is_err());
            assert!(request.mandatory_roots.is_empty());
            assert!(phase
                .read(|| request.extend_admitted_roots(std::iter::empty))
                .is_err());
            continue;
        }
        phase.read(|| request.extend_admitted_roots(roots))?;
        assert_eq!(request.mandatory_roots.len(), ids.len());
        assert!(ids
            .iter()
            .all(|id| request.contains_root(Family::Message, id)));
        let baseline = phase.finish()?;
        phase.read(|| {
            for _ in 0..5 {
                request.extend_admitted_roots(roots)?;
            }
            Ok(())
        })?;
        assert_eq!(phase.finish()?, baseline);
        phase.read(|| {
            request.extend_admitted_roots(|| std::iter::once((Family::Turn, ids[0].as_str())))
        })?;
        assert!(request.contains_root(Family::Turn, &ids[0]));
        assert_eq!(request.mandatory_roots.len(), ids.len() + 1);
    }
    Ok(())
}

#[test]
fn preparation_view_borrows_frozen_selectors_and_moves_admitted_roots() -> Result<()> {
    use crate::{
        config::StateMemoryLimits,
        diagnostics::resource_io::{cloned_value_material, ResourceReadMaterial},
        runtime::{
            input_evidence_budget::InputEvidenceBudgetLedger,
            resident_input_evidence::{InputQueryRead, InputQuerySelection},
        },
    };
    let scope = scope();
    let ledger = InputEvidenceBudgetLedger::new(StateMemoryLimits::default())?;
    let request = InputEvidenceLoadRequest {
        query: Some(InputQueryRead {
            selection: InputQuerySelection {
                required_keys: (0..128)
                    .map(|index| Key::new(Family::Message, format!("selected-{index}")))
                    .collect(),
                birth_after: Some(0),
            },
            ledger: ledger.clone(),
        }),
        windows: vec![InputWindowRequest {
            selector: InputWindowSelector::RecentBriefs,
            limit: 64,
        }],
        mandatory_roots: BTreeSet::from([Key::new(Family::Message, "pending")]),
        interrupted_sources: BTreeSet::from(["interrupted".into()]),
        selected_completion_brief_ids: BTreeSet::from(["head".into()]),
        record_limit: 4096,
        byte_limit: 4 * 1024 * 1024,
    };
    // The old whole-request clone cannot fit, but root expansion can.
    assert!(cloned_value_material(&request)?.1 * 8 > 4096);
    let phase = ResourceReadMaterial::with_test_limits(&ledger, &scope, 1024 * 1024, 4096)?;
    let mut view = request.borrowed();
    let baseline = phase.finish()?;
    phase.read(|| {
        for _ in 0..100 {
            view.insert_admitted_root(Family::Message, "pending")?;
            view.insert_admitted_completion_brief("head")?;
        }
        Ok(())
    })?;
    assert_eq!(phase.finish()?, baseline);
    phase.read(|| {
        view.insert_admitted_root(Family::Turn, "pending")?;
        view.insert_admitted_completion_brief("new-head")
    })?;
    assert!(std::ptr::eq(
        view.query.unwrap(),
        request.query.as_ref().unwrap()
    ));
    assert!(std::ptr::eq(view.windows, request.windows.as_slice()));
    assert!(std::ptr::eq(
        view.interrupted_sources,
        &request.interrupted_sources
    ));
    assert!(matches!(view.mandatory_roots, Cow::Owned(_)));
    assert!(matches!(view.selected_completion_brief_ids, Cow::Owned(_)));
    let expanded = phase.finish()?;
    phase.read(|| {
        for _ in 0..100 {
            view.insert_admitted_root(Family::Turn, "pending")?;
            view.insert_admitted_completion_brief("new-head")?;
        }
        Ok(())
    })?;
    assert_eq!(phase.finish()?, expanded);
    let root = view.mandatory_roots.first().unwrap() as *const Key;
    let roots = view.mandatory_roots.into_owned();
    assert_eq!(roots.first().unwrap() as *const Key, root);
    assert_eq!(request.mandatory_roots.len(), 1);
    assert_eq!(request.selected_completion_brief_ids.len(), 1);
    Ok(())
}

#[test]
fn preparation_view_preserves_header_only_failure_latch() -> Result<()> {
    use crate::{
        config::StateMemoryLimits, diagnostics::resource_io::ResourceReadMaterial,
        runtime::input_evidence_budget::InputEvidenceBudgetLedger,
    };
    let scope = scope();
    let ledger = InputEvidenceBudgetLedger::new(StateMemoryLimits::default())?;
    for completion in [false, true] {
        let phase = ResourceReadMaterial::with_test_limits(
            &ledger,
            &scope,
            (scope.agent_id.len() as u64 + 256) * 8,
            64,
        )?;
        let request = InputEvidenceLoadRequest {
            query: None,
            windows: Vec::new(),
            mandatory_roots: BTreeSet::from([Key::new(Family::Message, "pending")]),
            interrupted_sources: Default::default(),
            selected_completion_brief_ids: BTreeSet::from(["head".into()]),
            record_limit: 1024,
            byte_limit: 4 * 1024 * 1024,
        };
        let mut view = request.borrowed();
        let baseline = phase.finish()?;
        phase.read(|| {
            view.insert_admitted_root(Family::Message, "pending")?;
            view.insert_admitted_completion_brief("head")
        })?;
        assert_eq!(phase.finish()?, baseline);
        assert!(phase
            .read(|| {
                if completion {
                    view.insert_admitted_completion_brief("new-head")
                } else {
                    view.insert_admitted_root(Family::Turn, "pending")
                }
            })
            .is_err());
        assert!(phase
            .read(|| view.insert_admitted_root(Family::Message, "pending"))
            .is_err());
        assert!(phase
            .read(|| view.insert_admitted_completion_brief("head"))
            .is_err());
        assert!(matches!(view.mandatory_roots, Cow::Borrowed(_)));
        assert!(matches!(
            view.selected_completion_brief_ids,
            Cow::Borrowed(_)
        ));
    }
    Ok(())
}

fn identity() -> AgentIdentityRecord {
    AgentIdentityRecord::new(
        "agent-a",
        AgentKind::Named,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    )
}
fn message(id: &str) -> MessageEnvelope {
    message_for("agent-a", id)
}

fn message_for(agent: &str, id: &str) -> MessageEnvelope {
    let mut value = MessageEnvelope::new(
        agent,
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text { text: id.into() },
    );
    value.id = id.into();
    value.created_at = time();
    value
}
fn request(selector: InputWindowSelector, limit: usize) -> InputEvidenceLoadRequest {
    InputEvidenceLoadRequest {
        query: None,
        selected_completion_brief_ids: Default::default(),
        interrupted_sources: Default::default(),
        windows: vec![InputWindowRequest { selector, limit }],
        mandatory_roots: BTreeSet::new(),
        record_limit: 1024,
        byte_limit: 1024 * 1024,
    }
}
fn current(snapshot: InputEvidenceBootstrapSnapshot) -> InputEvidenceCurrentSnapshot {
    match snapshot {
        InputEvidenceBootstrapSnapshot::Current(x) => x,
        other => panic!("unexpected snapshot: {other:?}"),
    }
}

#[test]
fn canonical_revision_is_scoped_and_published_with_prune() -> Result<()> {
    let (_home, db) = fresh()?;
    let left = Key::new(Family::Message, "left");
    let right = Key::new(Family::Message, "right");
    let foreign = InputEvidenceScope {
        identity_incarnation: 2,
        ..scope()
    };
    db.transaction(|tx| {
        assert_eq!(canonical_input::revision_on(tx, &scope(), &left)?, None);
        let left_message = append_message_tx(tx, &message("left"))?.0;
        let right_message = append_message_tx(tx, &message("right"))?.0;
        register_committed_input_evidence_tx(
            tx,
            &scope(),
            &[
                CanonicalInputEvidence::Message(left_message),
                CanonicalInputEvidence::Message(right_message),
            ],
        )?;
        assert_eq!(canonical_input::revision_on(tx, &scope(), &left)?, Some(1));
        assert_eq!(canonical_input::revision_on(tx, &scope(), &right)?, Some(1));
        assert_eq!(canonical_input::revision_on(tx, &foreign, &left)?, None);
        prune_input_evidence_for_test_tx(tx, &scope(), std::slice::from_ref(&left))?;
        Ok(())
    })?;
    db.transaction(|tx| {
        assert_eq!(canonical_input::revision_on(tx, &scope(), &left)?, None);
        assert_eq!(
            canonical_input::prune_revision_on(tx, &scope(), &left)?,
            Some(2)
        );
        assert_eq!(
            canonical_input::prune_revision_on(tx, &foreign, &left)?,
            None
        );
        assert_eq!(canonical_input::revision_on(tx, &scope(), &right)?, Some(1));
        Ok(())
    })
}

#[test]
fn input_snapshot_consumes_original_scope_decode() -> Result<()> {
    let (_home, db) = fresh()?;
    db.transaction(|tx| {
        let scope = scope();
        let read = ContextDurableRead::new(tx, &scope.agent_id).scope_read()?;
        let state = read.facts().state.as_ref().unwrap().id.as_ptr();
        let identity = read.facts().identity.as_ref().unwrap().agent_id.as_ptr();
        let mut wanted = request(InputWindowSelector::GlobalTurns, 12);
        wanted.windows.clear();
        let snapshot = current(prepare_input_evidence_with_scope_read_tx(
            tx,
            &scope,
            wanted.borrowed(),
            false,
            read,
        )?);
        assert_eq!(snapshot.facts.state.as_ref().unwrap().id.as_ptr(), state);
        assert_eq!(
            snapshot.facts.identity.as_ref().unwrap().agent_id.as_ptr(),
            identity
        );
        Ok(())
    })
}

#[test]
fn input_snapshot_scope_transfer_rejects_foreign_transaction_and_canonical_drift() -> Result<()> {
    let (_home, db) = fresh()?;
    let (_other_home, other) = fresh()?;
    db.transaction(|tx| {
        let scope = scope();
        let wanted = request(InputWindowSelector::GlobalTurns, 12);
        other.transaction(|other_tx| {
            let read = ContextDurableRead::new(tx, &scope.agent_id).scope_read()?;
            assert_eq!(
                prepare_input_evidence_with_scope_read_tx(
                    other_tx,
                    &scope,
                    wanted.borrowed(),
                    false,
                    read
                )
                .unwrap_err()
                .to_string(),
                "context scope read belongs to another transaction or scope"
            );
            Ok(())
        })?;
        let read = ContextDurableRead::new(tx, &scope.agent_id).scope_read()?;
        tx.execute(
            "UPDATE agent_states SET control_revision=control_revision+1",
            [],
        )?;
        assert_eq!(
            prepare_input_evidence_with_scope_read_tx(tx, &scope, wanted.borrowed(), false, read)
                .unwrap_err()
                .to_string(),
            "context scope changed after its validated read"
        );
        assert_eq!(
            tx.query_row("SELECT COUNT(*) FROM input_evidence_current", [], |row| row
                .get::<_, i64>(0))?,
            0
        );
        Ok(())
    })
}

fn legacy(
    prepare: impl FnOnce(&Transaction<'_>) -> Result<()>,
) -> Result<(tempfile::TempDir, RuntimeDb)> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("runtime.sqlite");
    let mut connection = Connection::open(&path)?;
    ensure_migration_table(&connection)?;
    for migration in MIGRATIONS.iter().filter(|m| m.version <= 89) {
        apply_migration(&mut connection, migration)?;
    }
    {
        let tx = connection.transaction()?;
        upsert_agent_identity_tx(&tx, &identity())?;
        upsert_agent_state_tx(&tx, &AgentState::new("agent-a"))?;
        tx.execute("INSERT INTO storage_domains(domain,schema_version,import_status,canonical_source,updated_at) VALUES('context_episode_anchors',1,'complete','db',?1)",[time().to_rfc3339()])?;
        prepare(&tx)?;
        tx.commit()?;
    }
    drop(connection);
    let db = RuntimeDb::open_and_migrate(&path, directory.path().join("runtime.lock"))?;
    db.transaction(|tx| {
        tx.execute_batch(INPUT_EVIDENCE_SCHEMA)?;
        capture_input_evidence_upgrade_tx(tx, time())
    })?;
    Ok((directory, db))
}
fn fresh() -> Result<(tempfile::TempDir, RuntimeDb)> {
    let directory = tempfile::tempdir()?;
    let db = RuntimeDb::open_and_migrate(
        directory.path().join("runtime.sqlite"),
        directory.path().join("runtime.lock"),
    )?;
    db.transaction(|tx| {
        tx.execute_batch(INPUT_EVIDENCE_SCHEMA)?;
        capture_input_evidence_upgrade_tx(tx, time())?;
        upsert_agent_identity_tx(tx, &identity())?;
        upsert_agent_state_tx(tx, &AgentState::new("agent-a"))
    })?;
    Ok((directory, db))
}
fn tool() -> ToolExecutionRecord {
    ToolExecutionRecord {
        id: "tool-a".into(),
        agent_id: "agent-a".into(),
        work_item_id: None,
        turn_index: 1,
        turn_id: None,
        tool_name: "ExecCommand".into(),
        created_at: time(),
        completed_at: None,
        duration_ms: 0,
        authority_class: AuthorityClass::RuntimeInstruction,
        status: ToolExecutionStatus::Success,
        input: serde_json::json!({"cmd":"printf hello"}),
        output: serde_json::json!({"result":{"exit_status":0,"stdout_preview":"x".repeat(10*1024*1024),"stdout_artifact":{"id":"artifact-a"}}}),
        summary: "command completed".into(),
        call_binding: None,
        invocation_surface: None,
    }
}

#[test]
fn fixed_eligibility_is_metadata_only_and_tool_resident_does_not_pin_stdout() -> Result<()> {
    let (_directory, db) = legacy(|tx| insert_tool_evidence_tx(tx, &tool()))?;
    let count:i64=db.connection()?.query_row("SELECT COUNT(*) FROM input_evidence_eligibility WHERE family='tool_execution' AND length(fingerprint_json)<1024",[],|r|r.get(0))?;
    assert_eq!(count, 1);
    let mut policy = request(InputWindowSelector::RecentTools, 1);
    policy.byte_limit = 1;
    policy.record_limit = 0;
    let prepared =
        db.transaction(|tx| prepare_input_evidence_snapshot_tx(tx, &scope(), &policy))?;
    let captured = current(prepared).resident.capture()?;
    assert_eq!(captured.records.len(), 1);
    let record = &captured.records[0];
    assert!(record.resident_bytes < 4096);
    assert_eq!(record.locator.content_digest.len(), 64);
    let PreparedInputEvidence::ToolExecution(projected) = &record.record else {
        panic!("expected bounded tool")
    };
    assert!(projected.command.has_output_evidence);
    assert!(projected.command.has_artifact);
    assert_eq!(projected.command.exit_status, Some(0));
    assert!(!serde_json::to_string(projected)?.contains(&"x".repeat(1024)));
    Ok(())
}
#[test]
fn fixed_global_and_live_owner_tails_do_not_extend_on_later_calls() -> Result<()> {
    let (_directory, db) = legacy(|tx| {
        let mut work = WorkItemRecord::new("agent-a", "retained old owner", WorkItemState::Open);
        work.id = "work-old".into();
        work.created_at = time();
        tx.execute("INSERT INTO work_items(work_item_id,agent_id,state,objective,revision,created_at,updated_at,payload_json)
            VALUES(?1,?2,'open',?3,1,?4,?4,?5)",
            params![work.id,work.agent_id,work.objective,time().to_rfc3339(),serde_json::to_string(&work)?])?;
        let mut state = AgentState::new("agent-a");
        state.current_work_item_id = Some("work-old".into());
        upsert_agent_state_tx(tx, &state)?;
        for index in 1..=515 {
            let mut turn = TurnRecord::new("agent-a", format!("turn-{index:04}"), index);
            turn.created_at = time();
            turn.terminal = Some(crate::types::TurnTerminalSummary {
                kind: crate::types::TurnTerminalKind::Completed,
                reason: None,
                no_brief_reason: None,
                completed_at: time(),
                duration_ms: 0,
            });
            if index == 1 {
                turn.current_work_item_id = Some("work-old".into());
                turn.owner = Some(TurnOwner::WorkItem {
                    work_item_id: "work-old".into(),
                });
            }
            upsert_turn_record_tx(tx, &turn)?;
        }
        Ok(())
    })?;
    let eligible = |id: &str| -> Result<bool> {
        Ok(db.connection()?.query_row("SELECT EXISTS(SELECT 1 FROM input_evidence_eligibility WHERE family='turn' AND record_id=?1)",[id],|r|r.get(0))?)
    };
    assert!(eligible("turn-0001")?);
    assert!(!eligible("turn-0002")?);
    assert!(eligible("turn-0515")?);
    db.transaction(|tx| {
        upsert_turn_record_tx(tx, &TurnRecord::new("agent-a", "late-unqualified", 999))?;
        capture_input_evidence_upgrade_tx(tx, time())
    })?;
    assert!(!eligible("late-unqualified")?);
    let snapshot = db.transaction(|tx| {
        prepare_input_evidence_snapshot_tx(
            tx,
            &scope(),
            &request(InputWindowSelector::GlobalTurns, 3),
        )
    })?;
    let captured = current(snapshot).resident.capture()?;
    assert_eq!(
        captured.windows[0]
            .keys
            .iter()
            .map(|key| key.id.as_str())
            .collect::<Vec<_>>(),
        vec!["turn-0515", "turn-0514", "turn-0513"]
    );
    assert!(!captured.windows[0].is_exhaustive);
    assert!(db
        .transaction(|tx| prepare_input_evidence_snapshot_tx(
            tx,
            &scope(),
            &request(InputWindowSelector::GlobalTurns, 514)
        ))
        .is_err());
    Ok(())
}
#[test]
fn fresh_namespace_does_not_inherit_same_named_history_but_original_writer_qualifies() -> Result<()>
{
    let (_directory, db) = fresh()?;
    let turn = TurnRecord::new("agent-a", "old-unqualified", 1);
    db.transaction(|tx| upsert_turn_record_tx(tx, &turn))?;
    let captured = current(db.transaction(|tx| {
        prepare_input_evidence_snapshot_tx(
            tx,
            &scope(),
            &request(InputWindowSelector::GlobalTurns, 3),
        )
    })?)
    .resident
    .capture()?;
    assert!(captured.records.is_empty());
    let delta = db.transaction(|tx| {
        register_committed_input_evidence_tx(
            tx,
            &scope(),
            &[CanonicalInputEvidence::Turn(turn.clone())],
        )
    })?;
    assert_eq!(delta.records.len(), 1);
    let prepared_current = current(db.transaction(|tx| {
        load_input_evidence_snapshot_tx(tx, &scope(), &request(InputWindowSelector::GlobalTurns, 3))
    })?);
    assert_eq!(prepared_current.resident.capture()?.records.len(), 1);
    let mut successor = identity();
    successor.incarnation = 2;
    db.transaction(|tx| upsert_agent_identity_tx(tx, &successor))?;
    let new_scope = InputEvidenceScope {
        agent_id: "agent-a".into(),
        identity_incarnation: 2,
    };
    let successor = current(db.transaction(|tx| {
        prepare_input_evidence_snapshot_tx(
            tx,
            &new_scope,
            &request(InputWindowSelector::GlobalTurns, 3),
        )
    })?);
    assert!(successor.resident.capture()?.records.is_empty());
    assert!(matches!(
        db.transaction(|tx| load_input_evidence_snapshot_tx(
            tx,
            &scope(),
            &request(InputWindowSelector::GlobalTurns, 3)
        ))?,
        InputEvidenceBootstrapSnapshot::Retired { .. }
    ));
    Ok(())
}
#[test]
fn legacy_message_remains_owned_and_versioned_across_writer_ack() -> Result<()> {
    let (_directory, db) = legacy(|tx| {
        append_message_tx(tx, &message("legacy-writer"))?;
        Ok(())
    })?;
    let key = Key::new(Family::Message, "legacy-writer");
    let mut wanted = request(InputWindowSelector::GlobalTurns, 1);
    wanted.windows.clear();
    wanted.mandatory_roots.insert(key.clone());
    let prepared =
        current(db.transaction(|tx| prepare_input_evidence_snapshot_tx(tx, &scope(), &wanted))?);
    let original = prepared
        .resident
        .capture()?
        .records
        .into_iter()
        .find(|record| record.locator.key == key)
        .context("legacy Message was not prepared")?
        .locator
        .clone();
    let revision = || db.transaction(|tx| canonical_input::revision_on(tx, &scope(), &key));
    assert_eq!(revision()?, Some(original.revision));
    let rolled_back: Result<()> = db.transaction(|tx| {
        let actual = append_message_tx(tx, &message("legacy-writer"))?.0;
        register_committed_input_evidence_tx(
            tx,
            &scope(),
            &[CanonicalInputEvidence::Message(actual)],
        )?;
        anyhow::bail!("rollback writer proof")
    });
    assert!(rolled_back.is_err());
    assert_eq!(revision()?, Some(original.revision));
    let delta = db.transaction(|tx| {
        let actual = append_message_tx(tx, &message("legacy-writer"))?.0;
        let mut wrong = actual.clone();
        wrong.body = MessageBody::Text {
            text: "not canonical".into(),
        };
        assert!(register_committed_input_evidence_tx(
            tx,
            &scope(),
            &[CanonicalInputEvidence::Message(wrong)],
        )
        .is_err());
        register_committed_input_evidence_tx(
            tx,
            &scope(),
            &[CanonicalInputEvidence::Message(actual)],
        )
    })?;
    let updated = &delta.records[0].locator;
    assert_eq!(updated.key, original.key);
    assert_eq!(updated.scope, original.scope);
    assert_eq!(updated.content_digest, original.content_digest);
    assert_eq!(revision()?, Some(updated.revision));
    db.transaction(|tx| prepare_input_evidence_snapshot_tx(tx, &scope(), &wanted))?;
    assert_eq!(revision()?, Some(updated.revision));
    Ok(())
}

#[test]
fn qualified_registration_rolls_back_with_canonical_sql_and_rejects_candidate_mismatch(
) -> Result<()> {
    let (_directory, db) = fresh()?;
    let failed: Result<()> = db.transaction(|tx| {
        let actual = append_message_tx(tx, &message("rolled-back"))?.0;
        register_committed_input_evidence_tx(
            tx,
            &scope(),
            &[CanonicalInputEvidence::Message(actual)],
        )?;
        anyhow::bail!("rollback")
    });
    assert!(failed.is_err());
    let count: i64 = db.connection()?.query_row(
        "SELECT (SELECT COUNT(*) FROM messages)+(SELECT COUNT(*) FROM input_evidence_current)",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(count, 0);
    db.transaction(|tx| {
        append_message_tx(tx, &message("message-a"))?;
        Ok(())
    })?;
    let wrong = message("message-a");
    assert!(db
        .transaction(|tx| register_committed_input_evidence_tx(
            tx,
            &scope(),
            &[CanonicalInputEvidence::Message(wrong.clone())]
        ))
        .is_err());
    Ok(())
}
#[test]
fn current_alias_revision_changes_without_mutating_or_pinning_old_allocations() -> Result<()> {
    let (_directory, db) = fresh()?;
    let old = TurnRecord::new("agent-a", "turn-a", 1);
    db.transaction(|tx| {
        upsert_turn_record_tx(tx, &old)?;
        register_committed_input_evidence_tx(
            tx,
            &scope(),
            &[CanonicalInputEvidence::Turn(old.clone())],
        )
    })?;
    let root = Arc::new(
        current(db.transaction(|tx| {
            load_input_evidence_snapshot_tx(
                tx,
                &scope(),
                &request(InputWindowSelector::GlobalTurns, 1),
            )
        })?)
        .resident,
    );
    let weak_root = Arc::downgrade(&root);
    let captured = root.capture()?;
    let old_record = captured.records[0].clone();
    drop(root);
    assert!(weak_root.upgrade().is_none());
    let mut updated = old.clone();
    updated.waiting_condition_ids.push("wait-a".into());
    let delta = db.transaction(|tx| {
        upsert_turn_record_tx(tx, &updated)?;
        register_committed_input_evidence_tx(
            tx,
            &scope(),
            &[CanonicalInputEvidence::Turn(updated.clone())],
        )
    })?;
    assert!(delta.records[0].locator.revision > old_record.locator.revision);
    let PreparedInputEvidence::Turn(old_turn) = &old_record.record else {
        panic!()
    };
    assert!(old_turn.waiting_condition_ids.is_empty());
    let latest = current(db.transaction(|tx| {
        load_input_evidence_snapshot_tx(tx, &scope(), &request(InputWindowSelector::GlobalTurns, 1))
    })?)
    .resident
    .capture()?;
    let PreparedInputEvidence::Turn(new_turn) = &latest.records[0].record else {
        panic!()
    };
    assert_eq!(new_turn.waiting_condition_ids, vec!["wait-a".to_string()]);
    Ok(())
}
#[test]
fn scoped_tombstone_takes_precedence_over_retained_unbound_body() -> Result<()> {
    let (_directory, db) = fresh()?;
    let id = "retained-unbound";
    let mut policy = request(InputWindowSelector::TrustedOperator, 1);
    policy.mandatory_roots.insert(Key::new(Family::Message, id));
    db.transaction(|tx| {
        append_message_tx(tx, &message(id))?;
        // A tombstone is allowed to outlive the generation stamp on the row.
        tx.execute(
            "INSERT INTO input_evidence_prune_tombstones
              (agent_id,identity_incarnation,family,record_id,prune_revision)
             VALUES ('agent-a',1,'message',?1,2)",
            [id],
        )?;
        Ok(())
    })?;
    let unavailable = db
        .transaction(|tx| load_input_evidence_snapshot_tx(tx, &scope(), &policy))
        .unwrap_err();
    assert!(unavailable
        .to_string()
        .contains("mandatory evidence unavailable: message:retained-unbound"));
    db.transaction(|tx| {
        tx.execute(
            "UPDATE messages SET identity_incarnation=1,input_evidence_revision=3 WHERE evidence_id=?1",
            [id],
        )?;
        Ok(())
    })?;
    let conflict = db
        .transaction(|tx| load_input_evidence_snapshot_tx(tx, &scope(), &policy))
        .unwrap_err();
    assert!(conflict
        .to_string()
        .contains("pruned evidence reappeared without committed writer"));
    Ok(())
}

#[test]
fn prune_keeps_old_snapshot_bytes_and_refuses_missing_mandatory_capture() -> Result<()> {
    let (_directory, db) = fresh()?;
    let input = db.transaction(|tx| {
        let actual = append_message_tx(tx, &message("message-a"))?.0;
        register_committed_input_evidence_tx(
            tx,
            &scope(),
            &[CanonicalInputEvidence::Message(actual.clone())],
        )?;
        Ok(actual)
    })?;
    let mut policy = request(InputWindowSelector::TrustedOperator, 1);
    policy
        .mandatory_roots
        .insert(Key::new(Family::Message, &input.id));
    let old = current(db.transaction(|tx| load_input_evidence_snapshot_tx(tx, &scope(), &policy))?)
        .resident
        .capture()?;
    let removal = db.transaction(|tx| {
        prune_input_evidence_for_test_tx(tx, &scope(), &[Key::new(Family::Message, &input.id)])
    })?;
    assert_eq!(removal.removals.len(), 1);
    assert!(db
        .transaction(|tx| load_input_evidence_snapshot_tx(tx, &scope(), &policy))
        .is_err());
    assert_eq!(old.records[0].locator.key.id, input.id);
    let PreparedInputEvidence::Message(retained) = &old.records[0].record else {
        panic!()
    };
    assert_eq!(retained.body, input.body);
    assert!(db
        .transaction(|tx| {
            let actual = append_message_tx(tx, &message("present"))?.0;
            register_committed_input_evidence_tx(
                tx,
                &scope(),
                &[CanonicalInputEvidence::Message(actual)],
            )?;
            prune_input_evidence_for_test_tx(
                tx,
                &scope(),
                &[Key::new(Family::Message, "never-owned")],
            )
        })
        .is_err());
    Ok(())
}
#[test]
fn coherent_read_transaction_preserves_old_alias_and_canonical_payload_together() -> Result<()> {
    let (_directory, db) = fresh()?;
    let old = TurnRecord::new("agent-a", "turn-a", 1);
    db.transaction(|tx| {
        upsert_turn_record_tx(tx, &old)?;
        register_committed_input_evidence_tx(
            tx,
            &scope(),
            &[CanonicalInputEvidence::Turn(old.clone())],
        )
    })?;
    let mut reader = db.connection()?;
    let tx = reader.transaction()?;
    let first = current(load_input_evidence_snapshot_tx(
        &tx,
        &scope(),
        &request(InputWindowSelector::GlobalTurns, 1),
    )?);
    let mut next = old.clone();
    next.waiting_condition_ids.push("wait-a".into());
    db.transaction(|writer| {
        upsert_turn_record_tx(writer, &next)?;
        register_committed_input_evidence_tx(
            writer,
            &scope(),
            &[CanonicalInputEvidence::Turn(next.clone())],
        )
    })?;
    let second = current(load_input_evidence_snapshot_tx(
        &tx,
        &scope(),
        &request(InputWindowSelector::GlobalTurns, 1),
    )?);
    assert_eq!(
        first.resident.capture()?.records[0].locator,
        second.resident.capture()?.records[0].locator
    );
    tx.commit()?;
    let fresh = current(db.transaction(|tx| {
        load_input_evidence_snapshot_tx(tx, &scope(), &request(InputWindowSelector::GlobalTurns, 1))
    })?);
    assert_ne!(
        fresh.resident.capture()?.records[0].locator,
        first.resident.capture()?.records[0].locator
    );
    Ok(())
}

#[test]
fn selected_turn_and_message_closure_materialize_frozen_full_transcript() -> Result<()> {
    let owner = crate::types::TurnOwner::WorkItem {
        work_item_id: "owned-work".into(),
    };
    let (_directory, db) = legacy(|tx| {
        let input = message("accepted-old-turn");
        append_message_tx(tx, &input)?;
        for index in 1..=2 {
            let mut turn = TurnRecord::new("agent-a", format!("turn-{index}"), index);
            turn.owner = Some(owner.clone());
            turn.current_work_item_id = owner.work_item_id().map(str::to_owned);
            if index == 1 {
                turn.input_message_ids.push(input.id.clone());
            }
            if index == 2 {
                turn.replay = Some(crate::types::TurnReplayProvenance {
                    source_message_id: input.id.clone(),
                    source_turn_id: "turn-1".into(),
                    reason: "retry".into(),
                    prior_terminal: None,
                });
            }
            upsert_turn_record_tx(tx, &turn)?;
            let mut entry = TranscriptEntry::new(
                "agent-a",
                TranscriptEntryKind::AssistantRound,
                None,
                None,
                serde_json::json!({"turn_id":format!("turn-{index}"),"text":format!("trace-{index}")}),
            );
            entry.id = format!("trace-{index}");
            entry.created_at = time();
            append_transcript_entry_tx(tx, &entry)?;
        }
        Ok(())
    })?;
    // Replay closes over the source message's immutable actual assignment,
    // rather than granting a body from its preallocation hint.
    let replay_capture = current(db.transaction(|tx| {
        prepare_input_evidence_snapshot_tx(
            tx,
            &scope(),
            &request(InputWindowSelector::GlobalTurns, 1),
        )
    })?)
    .resident
    .capture()?;
    assert!(replay_capture
        .lookup(&Key::new(Family::Turn, "turn-1"))?
        .is_some());
    assert!(replay_capture
        .lookup(&Key::new(Family::Message, "accepted-old-turn"))?
        .is_some());
    assert!(replay_capture.turn_transcript_keys.is_empty());
    let mut policy = request(InputWindowSelector::OwnerTurns { owner }, 2);
    policy
        .mandatory_roots
        .insert(Key::new(Family::Message, "accepted-old-turn"));
    let prepared =
        current(db.transaction(|tx| prepare_input_evidence_snapshot_tx(tx, &scope(), &policy))?);
    let captured = prepared.resident.capture()?;
    let ids = captured
        .records
        .iter()
        .map(|x| x.locator.key.id.as_str())
        .collect::<BTreeSet<_>>();
    assert!(ids.contains("turn-1") && ids.contains("turn-2"));
    assert!(ids.contains("trace-1") && ids.contains("trace-2"));
    let read =
        current(db.transaction(|tx| load_input_evidence_snapshot_tx(tx, &scope(), &policy))?);
    assert_eq!(read.resident.capture()?.records, captured.records);
    let old = captured;
    let delta = db.transaction(|tx| {
        prune_input_evidence_for_test_tx(tx, &scope(), &[Key::new(Family::Transcript, "trace-1")])
    })?;
    assert!(prepared
        .resident
        .with_committed(&delta, policy.mandatory_roots.clone())?
        .is_none());
    let cold_after_prune =
        current(db.transaction(|tx| load_input_evidence_snapshot_tx(tx, &scope(), &policy))?);
    assert!(!cold_after_prune
        .resident
        .capture()?
        .records
        .iter()
        .any(|x| x.locator.key.id == "trace-1"));
    assert!(old.records.iter().any(|x| x.locator.key.id == "trace-1"));
    Ok(())
}

#[test]
fn qualification_window_accumulator_keeps_every_owner_beyond_former_quota() -> Result<()> {
    let mut selected = BTreeSet::new();
    let mut bytes = 0;
    for owner in 0..128 {
        extend_metadata_selection(
            &mut selected,
            &mut bytes,
            (0..512).map(|turn| Key::new(Family::Turn, format!("owner-{owner}-turn-{turn}"))),
        )?;
    }
    assert_eq!(selected.len(), MAX_RECORDS);
    extend_metadata_selection(
        &mut selected,
        &mut bytes,
        (0..512).map(|turn| Key::new(Family::Turn, format!("owner-129-turn-{turn}"))),
    )?;
    assert_eq!(selected.len(), MAX_RECORDS + 512);
    Ok(())
}

#[test]
fn command_preview_is_safe_and_writer_cold_projection_match() -> Result<()> {
    for command in [
        "curl -H 'Authorization: Bearer secret-value' https://example.invalid".to_string(),
        "cat <<EOF\nsecret body\nEOF".into(),
        "x".repeat(MAX_COMMAND_PREVIEW_INPUT_BYTES + 1),
    ] {
        let mut tool = tool();
        tool.input = serde_json::json!({"cmd":command});
        let (_directory, db) = legacy(|tx| insert_tool_evidence_tx(tx, &tool))?;
        let cold = current(db.transaction(|tx| {
            prepare_input_evidence_snapshot_tx(
                tx,
                &scope(),
                &request(InputWindowSelector::RecentTools, 1),
            )
        })?)
        .resident
        .capture()?;
        let expected = project_tool_record(&tool)?;
        let Some(PreparedInputEvidence::ToolExecution(actual)) = cold
            .lookup(&Key::new(Family::ToolExecution, "tool-a"))?
            .map(|r| &r.record)
        else {
            panic!("missing Tool projection")
        };
        assert_eq!(actual, &expected);
        let rendered = actual.command.command_preview.as_ref().unwrap();
        assert!(!rendered.contains("secret-value"));
        if command.len() > MAX_COMMAND_PREVIEW_INPUT_BYTES {
            assert_eq!(rendered, OVERSIZED_COMMAND_PREVIEW);
        }
    }
    Ok(())
}

#[test]
fn tool_projection_matches_writer_for_arbitrary_json_fields() -> Result<()> {
    use serde_json::{json, Value};

    let (_directory, db) = fresh()?;
    let mut template = tool();
    template.output = json!({});
    db.transaction(|tx| {
        for (index, value) in [
            Value::Null,
            json!({"cmd": "printf hello"}),
            json!(["printf hello"]),
            json!(false),
            json!(true),
            json!(0),
            json!(-1),
            json!(1.5),
            json!(u64::MAX),
            json!("1"),
            json!("promoted_to_task"),
        ]
        .into_iter()
        .enumerate()
        {
            let mut tool = template.clone();
            tool.id = format!("tool-fields-{index}");
            tool.input = json!({"cmd": value, "items": value});
            tool.output = json!({"result": {
                "disposition": value, "task_handle": {"task_id": value},
                "exit_status": value, "exit_code": 0,
                "truncated": value, "stdout_truncated": value,
                "artifacts": value, "stdout_preview": value,
            }});
            insert_tool_evidence_tx(tx, &tool)?;
            assert_eq!(
                tool_projection_on(tx, &tool.agent_id, &tool.id)?,
                project_tool_record(&tool)?,
                "field type: {value:?}"
            );
        }
        Ok(())
    })
}

#[test]
fn tool_projection_matches_writer_for_wrapped_and_batch_results() -> Result<()> {
    use serde_json::{json, Value};

    let (_directory, db) = fresh()?;
    let mut tool = tool();
    tool.tool_name = "ExecCommandBatch".into();
    tool.input = json!({"items": [{}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}]});
    let items = json!([
        null, "not JSON", 0, true, [],
        {"disposition": {}, "exit_status": "0"},
        {"exit_status": null, "exit_code": 0},
        {"exit_status": 18446744073709551615_u64},
        {"result": null, "exit_status": 0},
        {"result": {"exit_code": 0}},
        {"result": {"exit_status": 1}},
        {"result": {"disposition": "promoted_to_task"}},
        {"exit_status": 0}
    ]);
    db.transaction(|tx| {
        for (index, output) in [
            Value::Null,
            json!("not JSON"),
            json!(false),
            json!(1),
            json!([]),
            json!({"exit_code": 0}),
            json!({"result": null, "exit_code": 0}),
            json!({"result": "not JSON", "exit_code": 0}),
            json!({"envelope": {"result": {"exit_code": 0}}}),
            json!({"envelope": {"result": null}, "exit_code": 0}),
            json!({"result": null, "envelope": {"result": {"exit_code": 0}}}),
            json!({"items": {"not_an_array": {"exit_status": 0}}}),
            json!({"items": items}),
            json!({"result": {"items": items}}),
            json!({"envelope": {"result": {"items": items}}}),
        ]
        .into_iter()
        .enumerate()
        {
            tool.id = format!("tool-output-{index}");
            tool.output = output;
            insert_tool_evidence_tx(tx, &tool)?;
            assert_eq!(
                tool_projection_on(tx, &tool.agent_id, &tool.id)?,
                project_tool_record(&tool)?,
                "output: {:?}",
                tool.output
            );
        }
        Ok(())
    })
}

#[test]
fn failed_legacy_tool_arguments_qualify_and_reload_after_reopen() -> Result<()> {
    let mut tool = tool();
    tool.tool_name = "ExecCommandBatch".into();
    tool.status = ToolExecutionStatus::Error;
    tool.input = serde_json::json!({"cmd": {"cmd": "printf hello", "max_output_tokens": 100}});
    tool.output = serde_json::json!({"error": "invalid arguments"});
    let (_directory, db) = legacy(|tx| {
        insert_tool_evidence_tx(tx, &tool)?;
        let mut turn = TurnRecord::new("agent-a", "legacy-turn", 1);
        turn.tool_execution_ids.push(tool.id.clone());
        upsert_turn_record_tx(tx, &turn)
    })?;
    let mut policy = request(InputWindowSelector::RecentTools, 0);
    policy.windows.clear();
    policy
        .mandatory_roots
        .insert(Key::new(Family::Turn, "legacy-turn"));
    let mandatory: bool = db.connection()?.query_row(
        "SELECT mandatory FROM input_evidence_eligibility WHERE family='tool_execution' AND record_id=?1",
        [&tool.id], |row| row.get(0),
    )?;
    assert!(mandatory);
    let key = Key::new(Family::ToolExecution, &tool.id);
    let prepared =
        current(db.transaction(|tx| prepare_input_evidence_snapshot_tx(tx, &scope(), &policy))?)
            .resident
            .capture()?;
    let expected = project_tool_record(&tool)?;
    assert!(expected.command.command_preview.is_none());
    assert_eq!(
        prepared.lookup(&key)?.map(|record| &record.record),
        Some(&PreparedInputEvidence::ToolExecution(expected)),
    );
    let path = db.path().to_owned();
    let lock = db.lock_path().to_owned();
    drop(db);
    let reopened = RuntimeDb::open_and_migrate(path, lock)?;
    let reloaded =
        current(reopened.transaction(|tx| load_input_evidence_snapshot_tx(tx, &scope(), &policy))?)
            .resident
            .capture()?;
    assert_eq!(reloaded.records, prepared.records);
    let payload: String = reopened.connection()?.query_row(
        "SELECT payload_json FROM tool_executions WHERE evidence_id=?1",
        [&tool.id],
        |row| row.get(0),
    )?;
    assert_eq!(serde_json::from_str::<ToolExecutionRecord>(&payload)?, tool);
    Ok(())
}

#[test]
fn qualified_related_projection_refresh_uses_original_transaction() -> Result<()> {
    let (_directory, db) = fresh()?;
    let input = db.transaction(|tx| {
        let actual = append_message_tx(tx, &message("message-a"))?.0;
        register_committed_input_evidence_tx(
            tx,
            &scope(),
            &[CanonicalInputEvidence::Message(actual.clone())],
        )?;
        Ok(actual)
    })?;
    let owner = crate::types::TurnOwner::WorkItem {
        work_item_id: "owned-work".into(),
    };
    let mut turn = TurnRecord::new("agent-a", "turn-a", 1);
    turn.owner = Some(owner.clone());
    turn.current_work_item_id = owner.work_item_id().map(str::to_owned);
    turn.input_message_ids.push(input.id.clone());
    let delta = db.transaction(|tx| {
        upsert_turn_record_tx(tx, &turn)?;
        register_committed_input_evidence_tx(
            tx,
            &scope(),
            &[CanonicalInputEvidence::Turn(turn.clone())],
        )
    })?;
    assert_eq!(
        delta.message_turn_keys.get(&input.id),
        Some(&Some("turn-a".into()))
    );
    assert!(delta
        .records
        .iter()
        .any(|r| r.locator.key.family == Family::Message && r.locator.revision == 2));
    let policy = request(InputWindowSelector::OwnerTurns { owner }, 1);
    let before =
        current(db.transaction(|tx| load_input_evidence_snapshot_tx(tx, &scope(), &policy))?);
    let mut trace = TranscriptEntry::new(
        "agent-a",
        TranscriptEntryKind::AssistantRound,
        None,
        None,
        serde_json::json!({"turn_id":"turn-a"}),
    );
    trace.id = "trace-a".into();
    trace.created_at = time();
    let delta = db.transaction(|tx| {
        let actual = append_transcript_entry_tx(tx, &trace)?.0;
        register_committed_input_evidence_tx(
            tx,
            &scope(),
            &[CanonicalInputEvidence::Transcript(actual)],
        )
    })?;
    // The new child expands the closure without publishing another Turn revision.
    assert!(!delta
        .records
        .iter()
        .any(|r| r.locator.key.family == Family::Turn));
    let after = before
        .resident
        .with_committed(&delta, BTreeSet::new())?
        .unwrap()
        .capture()?;
    assert_eq!(after.transcripts_for_turns(&["turn-a".into()])?.len(), 1);
    assert_eq!(
        current(db.transaction(|tx| load_input_evidence_snapshot_tx(tx, &scope(), &policy))?)
            .resident
            .capture()?
            .records,
        after.records
    );
    Ok(())
}

#[test]
fn pending_preallocated_task_result_follows_typed_reply_but_not_turn_hint() -> Result<()> {
    use crate::types::{AdmissionContext, MessageDeliverySurface};
    let mut reply = message("reply-original");
    reply.kind = MessageKind::InternalFollowup;
    let mut result = message("message:agent-message-wait:task-a");
    result.kind = MessageKind::TaskResult;
    result.origin = MessageOrigin::Task {
        task_id: "task-a".into(),
    };
    result.authority_class = AuthorityClass::RuntimeInstruction;
    result.admission_context = Some(AdmissionContext::RuntimeOwned);
    result.delivery_surface = Some(MessageDeliverySurface::TaskRejoin);
    result.task_id = Some("task-a".into());
    result.turn_id = Some("turn:agent-message-wait:task-a".into());
    result.metadata = Some(
        serde_json::json!({"task_id":"task-a","task_kind":crate::types::AGENT_MESSAGE_WAIT_TASK_KIND,
        "task_status":"completed","task_detail":{"reply_content_source":"original_message","message_id":"reply-original"}}),
    );
    let (_directory, db) = fresh()?;
    db.transaction(|tx| {
        let original = append_message_tx(tx, &reply)?.0;
        let actual = append_message_tx(tx, &result)?.0;
        crate::runtime_db::repositories::upsert_queue_entry_tx(
            tx,
            &crate::types::QueueEntryRecord {
                message_id: actual.id.clone(),
                agent_id: actual.agent_id.clone(),
                priority: actual.priority.clone(),
                status: crate::types::QueueEntryStatus::Queued,
                created_at: actual.created_at,
                updated_at: actual.created_at,
            },
        )?;
        register_committed_input_evidence_tx(
            tx,
            &scope(),
            &[
                CanonicalInputEvidence::Message(actual.clone()),
                CanonicalInputEvidence::Message(original),
            ],
        )?;
        assert_eq!(
            task_reply_reference_on(tx, "agent-a", &actual.id)?,
            Some(reply.id.clone())
        );
        Ok(())
    })?;
    // An accepted queued input with an unassigned preallocated Turn hint.
    let mut policy = request(InputWindowSelector::GlobalTurns, 1);
    policy
        .mandatory_roots
        .insert(Key::new(Family::Message, &result.id));
    let captured =
        current(db.transaction(|tx| load_input_evidence_snapshot_tx(tx, &scope(), &policy))?)
            .resident
            .capture()?;
    assert!(captured
        .lookup(&Key::new(Family::Message, &reply.id))?
        .is_some());
    assert_eq!(captured.message_turn_keys.get(&result.id), Some(&None));
    assert!(captured
        .lookup(&Key::new(Family::Turn, result.turn_id.as_ref().unwrap()))
        .is_err());
    let mut untrusted = result.clone();
    untrusted.admission_context = None;
    assert!(!PreparedInputEvidence::Message(untrusted)
        .references()
        .contains(&Key::new(Family::Message, &reply.id)));
    Ok(())
}

#[test]
fn trigger_only_turn_closes_over_its_canonical_message() -> Result<()> {
    let (_directory, db) = legacy(|tx| {
        let input = append_message_tx(tx, &message("trigger-only-message"))?.0;
        let mut turn = TurnRecord::new("agent-a", "trigger-only-turn", 1);
        turn.trigger = Some(crate::types::TurnTriggerSummary::from_message(&input));
        assert!(turn.input_message_ids.is_empty());
        upsert_turn_record_tx(tx, &turn)
    })?;
    let captured = current(db.transaction(|tx| {
        prepare_input_evidence_snapshot_tx(
            tx,
            &scope(),
            &request(InputWindowSelector::GlobalTurns, 1),
        )
    })?)
    .resident
    .capture()?;
    assert!(captured
        .lookup(&Key::new(Family::Message, "trigger-only-message"))?
        .is_some());
    assert_eq!(
        captured.message_turn_keys.get("trigger-only-message"),
        Some(&None)
    );
    Ok(())
}

#[test]
fn transcript_writer_append_does_not_refresh_owning_turn_but_related_refresh_keeps_adopted_member(
) -> Result<()> {
    let owner = crate::types::TurnOwner::WorkItem {
        work_item_id: "owned-work".into(),
    };
    for adopted in [true, false] {
        let setup = |tx: &Transaction<'_>| {
            let mut turn = TurnRecord::new("agent-a", "old-turn", 1);
            turn.owner = Some(owner.clone());
            turn.current_work_item_id = owner.work_item_id().map(str::to_owned);
            upsert_turn_record_tx(tx, &turn)
        };
        let (_directory, db) = if adopted {
            legacy(setup)?
        } else {
            let pair = fresh()?;
            pair.1.transaction(setup)?;
            pair
        };
        let mut entry = TranscriptEntry::new(
            "agent-a",
            TranscriptEntryKind::AssistantRound,
            None,
            None,
            serde_json::json!({"turn_id":"old-turn"}),
        );
        entry.id = "new-transcript".into();
        let delta = db.transaction(|tx| {
            let actual = append_transcript_entry_tx(tx, &entry)?.0;
            register_committed_input_evidence_tx(
                tx,
                &scope(),
                &[CanonicalInputEvidence::Transcript(actual)],
            )
        })?;
        // The transcript append is the committed child; it never republishes
        // the owning Turn or its revision, adopted or not.
        assert!(!delta
            .records
            .iter()
            .any(|r| r.locator.key == Key::new(Family::Turn, "old-turn")));
        let captured = current(db.transaction(|tx| {
            prepare_input_evidence_snapshot_tx(
                tx,
                &scope(),
                &request(
                    InputWindowSelector::OwnerTurns {
                        owner: owner.clone(),
                    },
                    1,
                ),
            )
        })?)
        .resident
        .capture()?;
        let refreshed = db.transaction(|tx| {
            refresh_related_input_evidence_tx(tx, &scope(), &[Key::new(Family::Turn, "old-turn")])
        })?;
        assert_eq!(
            refreshed
                .records
                .iter()
                .any(|r| r.locator.key == Key::new(Family::Turn, "old-turn")),
            adopted
        );
        if adopted {
            assert!(captured
                .lookup(&Key::new(Family::Turn, "old-turn"))?
                .is_some());
            assert_eq!(
                captured.transcripts_for_turns(&["old-turn".into()])?.len(),
                1
            );
        } else {
            assert!(captured.records.is_empty());
        }
    }
    Ok(())
}

fn claim_only_attempt(db: &RuntimeDb) -> Result<ExecutionAttempt> {
    claim_only_attempt_with_hint(db, Some("claim-turn"), None)
}

fn claim_only_attempt_with_hint(
    db: &RuntimeDb,
    hint: Option<&str>,
    work_generation: Option<u64>,
) -> Result<ExecutionAttempt> {
    use crate::domain::execution_protocol::*;
    db.transaction(|tx| {
        let mut source = message("claim-source");
        source.turn_id = hint.map(str::to_owned);
        let (source, _) = append_message_tx(tx, &source)?;
        let mut state = AgentState::new("agent-a");
        state.status = crate::types::AgentStatus::AwakeRunning;
        state.current_run_id = Some("claim-run".into());
        upsert_agent_state_tx(tx, &state)?;
        crate::runtime_db::repositories::upsert_queue_entry_tx(
            tx,
            &crate::types::QueueEntryRecord {
                message_id: source.id.clone(),
                agent_id: "agent-a".into(),
                priority: Priority::Normal,
                status: crate::types::QueueEntryStatus::Dequeued,
                created_at: time(),
                updated_at: time(),
            },
        )?;
        register_committed_input_evidence_tx(
            tx,
            &scope(),
            &[CanonicalInputEvidence::Message(source.clone())],
        )?;
        let attempt = ExecutionAttempt {
            input_projection: None,
            attempt_id: "claim-attempt".into(),
            agent_id: "agent-a".into(),
            source_message_id: Some(source.id.clone()),
            source: ExecutionSource {
                identity: ExecutionSourceIdentity::QueueMessage {
                    message_id: source.id.clone(),
                },
                generation: source.message_seq.unwrap(),
            },
            binding: ExecutionBinding::Conversation {
                interaction_id: source.id,
            },
            provenance: ExecutionProvenance {
                origin: ExecutionOrigin::Operator,
                trust: ExecutionTrust::OperatorInstruction,
                priority: ExecutionPriority::Normal,
                correlation_id: None,
                causation_id: None,
            },
            admitted_fences: AdmittedFences {
                source_revision: source.message_seq.unwrap(),
                work_item_source_revision: None,
                work_item_generation: work_generation,
                rejoin: None,
                agent_control_revision: 1,
                host_registry_revision: 1,
            },
            state: ExecutionAttemptState::Open,
            run_id: None,
            turn_id: hint.map(str::to_owned),
            recovery_of_attempt_id: None,
            terminal_outcome_id: None,
            admitted_at: time().to_rfc3339(),
            terminal_at: None,
        };
        store_attempt(tx, &attempt)?;
        let delta = register_committed_input_evidence_tx(
            tx,
            &scope(),
            &[CanonicalInputEvidence::Attempt(attempt.clone())],
        )?;
        let observed = delta
            .records
            .iter()
            .find(|r| r.locator.key.family == Family::Attempt)
            .unwrap();
        assert_eq!(observed.attempt_turn_keys, Some(BTreeSet::new()));
        Ok(attempt)
    })
}
fn store_attempt(tx: &Transaction<'_>, attempt: &ExecutionAttempt) -> Result<()> {
    tx.execute("INSERT INTO execution_protocol_partitions(agent_id,updated_at) VALUES(?1,?2) ON CONFLICT(agent_id) DO NOTHING", params![attempt.agent_id, time().to_rfc3339()])?;
    tx.execute("INSERT INTO execution_protocol_attempts(agent_id,attempt_id,lifecycle_state,source_identity_json,source_generation,recovery_of_attempt_id,terminal_outcome_id,payload_json) VALUES(?1,?2,?3,?4,?5,?6,?7,?8) ON CONFLICT(agent_id,attempt_id) DO UPDATE SET lifecycle_state=excluded.lifecycle_state,terminal_outcome_id=excluded.terminal_outcome_id,payload_json=excluded.payload_json",
        params![attempt.agent_id,attempt.attempt_id,serde_json::to_value(attempt.state)?.as_str().unwrap(),serde_json::to_string(&attempt.source.identity)?,i64::try_from(attempt.source.generation)?,attempt.recovery_of_attempt_id,attempt.terminal_outcome_id,serde_json::to_string(attempt)?])?;
    Ok(())
}
fn interrupt_claim(db: &RuntimeDb, mut attempt: ExecutionAttempt) -> Result<()> {
    use crate::domain::execution_protocol::{
        ConversationOutcome, ExecutionOutcome, ExecutionOutcomeRecord,
    };
    db.transaction(|tx| {
        let outcome = ExecutionOutcomeRecord {
            outcome_id: "claim-interruption".into(), attempt_id: attempt.attempt_id.clone(),
            outcome: ExecutionOutcome::Conversation(ConversationOutcome::Interrupted { reason: "fixture interruption".into() }),
            created_at: time().to_rfc3339(),
        };
        attempt.state = crate::domain::execution_protocol::ExecutionAttemptState::Interrupted;
        attempt.terminal_at = Some(time().to_rfc3339());
        attempt.terminal_outcome_id = Some(outcome.outcome_id.clone());
        store_attempt(tx, &attempt)?;
        tx.execute("INSERT INTO execution_protocol_outcomes(agent_id,outcome_id,attempt_id,payload_json) VALUES(?1,?2,?3,?4)",
            params![attempt.agent_id, outcome.outcome_id, outcome.attempt_id, serde_json::to_string(&outcome)?])?;
        let mut state = AgentState::new("agent-a");
        state.status = crate::types::AgentStatus::Stopped;
        state.pending = 1;
        upsert_agent_state_tx(tx, &state)?;
        crate::runtime_db::repositories::upsert_queue_entry_tx(tx, &crate::types::QueueEntryRecord {
            message_id: "claim-source".into(), agent_id: "agent-a".into(), priority: Priority::Normal,
            status: crate::types::QueueEntryStatus::Interrupted, created_at: time(), updated_at: time(),
        })?;
        let source_key = Key::new(Family::Message, "claim-source");
        let source = decode_canonical(&source_key, &payload_on(tx, "agent-a", &source_key)?.context("fixture source")?, None)?;
        register_committed_input_evidence_tx(tx, &scope(), &[
            source, CanonicalInputEvidence::Attempt(attempt.clone()), CanonicalInputEvidence::Outcome(outcome),
        ])?;
        Ok(())
    })
}
#[test]
fn claim_only_interruption_and_restart_keep_verified_no_turn() -> Result<()> {
    let (_dir, db) = fresh()?;
    let attempt = claim_only_attempt(&db)?;
    let mut policy = request(InputWindowSelector::GlobalTurns, 12);
    policy
        .mandatory_roots
        .insert(Key::new(Family::Attempt, &attempt.attempt_id));
    interrupt_claim(&db, attempt)?;
    db.transaction(|tx| {
        let current = current(load_input_evidence_snapshot_tx(tx, &scope(), &policy)?);
        let capture = current.resident.capture()?;
        let record = capture
            .records
            .iter()
            .find(|r| r.locator.key.family == Family::Attempt)
            .unwrap();
        assert_eq!(record.attempt_turn_keys, Some(BTreeSet::new()));
        assert!(!record
            .references()
            .contains(&Key::new(Family::Turn, "claim-turn")));
        Ok(())
    })
}
#[test]
fn begin_turn_promotes_claim_metadata_before_interruption() -> Result<()> {
    let (_dir, db) = fresh()?;
    let attempt = claim_only_attempt(&db)?;
    db.transaction(|tx| {
        let mut turn = TurnRecord::new("agent-a", "claim-turn", 1);
        turn.input_message_ids.push("claim-source".into());
        turn.run_id = Some("claim-run".into());
        upsert_turn_record_tx(tx, &turn)?;
        let delta = register_committed_input_evidence_tx(
            tx,
            &scope(),
            &[CanonicalInputEvidence::Turn(turn)],
        )?;
        let record = delta
            .records
            .iter()
            .find(|r| r.locator.key.family == Family::Attempt)
            .unwrap();
        assert!(record
            .attempt_turn_keys
            .as_ref()
            .unwrap()
            .contains(&Key::new(Family::Turn, "claim-turn")));
        Ok(())
    })?;
    interrupt_claim(&db, attempt)?;
    db.transaction(|tx| {
        let current = current(load_input_evidence_snapshot_tx(
            tx,
            &scope(),
            &request(InputWindowSelector::GlobalTurns, 12),
        )?);
        assert!(current
            .resident
            .capture()?
            .records
            .iter()
            .any(|r| r.locator.key == Key::new(Family::Turn, "claim-turn")));
        Ok(())
    })
}
#[test]
fn actual_assignment_with_missing_turn_cannot_reuse_claim_only_proof() -> Result<()> {
    let (_dir, db) = fresh()?;
    let _attempt = claim_only_attempt(&db)?;
    db.connection()?.execute("INSERT INTO conversation_input_assignments(message_id,agent_id,turn_id,revision,assigned_at) VALUES('claim-source','agent-a','missing-started-turn',1,?1)",[time().to_rfc3339()])?;
    assert!(db
        .transaction(|tx| load_input_evidence_snapshot_tx(
            tx,
            &scope(),
            &request(InputWindowSelector::GlobalTurns, 12)
        ))
        .is_err());
    Ok(())
}
#[test]
fn successor_cannot_reuse_original_incarnation_claim_only_proof() -> Result<()> {
    let (_dir, db) = fresh()?;
    let attempt = claim_only_attempt(&db)?;
    db.transaction(|tx| {
        let mut successor = ContextDurableRead::new(tx, "agent-a")
            .scope_facts()?
            .identity
            .context("original fixture identity missing")?;
        successor.incarnation = 2;
        successor.updated_at += chrono::Duration::days(1);
        upsert_agent_identity_tx(tx, &successor)?;
        assert_eq!(
            ContextDurableRead::new(tx, "agent-a")
                .scope_facts()?
                .identity
                .unwrap()
                .incarnation,
            2
        );
        let next = InputEvidenceScope {
            agent_id: "agent-a".into(),
            identity_incarnation: 2,
        };
        assert!(attempt_turn::for_current(tx, &next, &binding_on(tx, &next)?, &attempt).is_err());
        Ok(())
    })?;
    let count: i64 = db.connection()?.query_row(
        "SELECT COUNT(*) FROM input_evidence_current WHERE identity_incarnation=2",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(count, 0);
    Ok(())
}
#[test]
fn fixed_closed_claim_is_history_only_and_cannot_reopen_or_adopt_a_late_turn() -> Result<()> {
    use crate::domain::execution_protocol::*;
    use crate::types::{QueueEntryRecord, QueueEntryStatus, TaskKind, TaskRecord, TaskStatus};
    for closed_state in [
        ExecutionAttemptState::Interrupted,
        ExecutionAttemptState::Settled,
    ] {
        for status in [
            QueueEntryStatus::Dropped,
            QueueEntryStatus::Aborted,
            QueueEntryStatus::Quarantined,
        ] {
            let (_dir, db) = legacy(|tx| {
                let mut work = WorkItemRecord::new("agent-a", "finished", WorkItemState::Completed);
                work.id = "closed-work".into();
                tx.execute("INSERT INTO work_items(work_item_id,agent_id,state,objective,revision,created_at,updated_at,payload_json) VALUES(?1,?2,'completed',?3,1,?4,?4,?5)",
                params![work.id,work.agent_id,work.objective,time().to_rfc3339(),serde_json::to_string(&work)?])?;
                tx.execute("INSERT INTO execution_protocol_work_items(agent_id,work_item_id,source_revision,generation,lifecycle_state,payload_json) VALUES('agent-a','closed-work',1,1,'terminal',?1)",
                [serde_json::to_string(&WorkItemExecutionRecord { source_revision:1, state:WorkItemExecutionState::Terminal { generation:1, completion:"done".into() } })?])?;
                let task = TaskRecord {
                    id: "closed-task".into(),
                    agent_id: "agent-a".into(),
                    kind: TaskKind::CommandTask,
                    status: TaskStatus::Completed,
                    created_at: time(),
                    updated_at: time(),
                    parent_message_id: None,
                    work_item_id: Some(work.id.clone()),
                    summary: None,
                    detail: None,
                    recovery: None,
                };
                crate::runtime_db::repositories::upsert_task_tx(tx, &task)?;
                let mut source = message("closed-source");
                source.kind = MessageKind::TaskResult;
                source.origin = MessageOrigin::Task {
                    task_id: task.id.clone(),
                };
                source.task_id = Some(task.id.clone());
                source.work_item_id = Some(work.id.clone());
                source.turn_id = Some("never-installed".into());
                let (source, _) = append_message_tx(tx, &source)?;
                crate::runtime_db::repositories::upsert_queue_entry_tx(
                    tx,
                    &QueueEntryRecord {
                        message_id: source.id.clone(),
                        agent_id: "agent-a".into(),
                        priority: Priority::Normal,
                        status: status.clone(),
                        created_at: time(),
                        updated_at: time(),
                    },
                )?;
                let mut brief = BriefRecord::new(
                    "agent-a",
                    crate::types::BriefKind::Result,
                    "done",
                    Some(source.id.clone()),
                    Some(task.id.clone()),
                );
                brief.work_item_id = Some(work.id.clone());
                brief.created_at = time();
                crate::runtime_db::evidence::insert_brief_evidence_tx(tx, &brief)?;
                let attempt = ExecutionAttempt {
                    input_projection: None,
                    attempt_id: "closed-claim".into(),
                    agent_id: "agent-a".into(),
                    source_message_id: Some(source.id.clone()),
                    source: ExecutionSource {
                        identity: ExecutionSourceIdentity::TaskResult {
                            task_id: task.id,
                            result_message_id: source.id,
                        },
                        generation: source.message_seq.unwrap(),
                    },
                    binding: ExecutionBinding::WorkItem {
                        work_item_id: work.id,
                    },
                    provenance: ExecutionProvenance {
                        origin: ExecutionOrigin::Operator,
                        trust: ExecutionTrust::OperatorInstruction,
                        priority: ExecutionPriority::Normal,
                        correlation_id: None,
                        causation_id: None,
                    },
                    admitted_fences: AdmittedFences {
                        source_revision: source.message_seq.unwrap(),
                        work_item_source_revision: Some(1),
                        work_item_generation: Some(1),
                        rejoin: None,
                        agent_control_revision: 1,
                        host_registry_revision: 1,
                    },
                    state: closed_state,
                    run_id: None,
                    turn_id: Some("never-installed".into()),
                    recovery_of_attempt_id: None,
                    terminal_outcome_id: Some("closed-outcome".into()),
                    admitted_at: time().to_rfc3339(),
                    terminal_at: Some(time().to_rfc3339()),
                };
                store_attempt(tx, &attempt)?;
                let outcome = ExecutionOutcomeRecord {
                    outcome_id: "closed-outcome".into(),
                    attempt_id: attempt.attempt_id.clone(),
                    outcome: ExecutionOutcome::WorkItem(
                        if closed_state == ExecutionAttemptState::Interrupted {
                            WorkItemOutcome::Interrupted {
                                reason: "stopped before Turn".into(),
                            }
                        } else {
                            WorkItemOutcome::Continue
                        },
                    ),
                    created_at: time().to_rfc3339(),
                };
                tx.execute("INSERT INTO execution_protocol_outcomes(agent_id,outcome_id,attempt_id,payload_json) VALUES('agent-a',?1,?2,?3)",
                params![outcome.outcome_id,outcome.attempt_id,serde_json::to_string(&outcome)?])?;
                if closed_state == ExecutionAttemptState::Interrupted
                    && status == QueueEntryStatus::Quarantined
                {
                    let mut retry = attempt.clone();
                    retry.attempt_id = "closed-retry".into();
                    retry.recovery_of_attempt_id = Some(attempt.attempt_id.clone());
                    retry.terminal_outcome_id = Some("retry-outcome".into());
                    store_attempt(tx, &retry)?;
                    let mut retry_outcome = outcome.clone();
                    retry_outcome.attempt_id = retry.attempt_id;
                    retry_outcome.outcome_id = "retry-outcome".into();
                    tx.execute("INSERT INTO execution_protocol_outcomes(agent_id,outcome_id,attempt_id,payload_json) VALUES('agent-a',?1,?2,?3)",
                        params![retry_outcome.outcome_id,retry_outcome.attempt_id,serde_json::to_string(&retry_outcome)?])?;
                }

                Ok(())
            })?;
            db.transaction(|tx| {
            let payload = payload_on(tx,"agent-a",&Key::new(Family::Attempt,"closed-claim"))?.unwrap();
            let attempt: ExecutionAttempt = serde_json::from_str(&payload)?;
            let json: String = tx.query_row("SELECT proof_json FROM input_evidence_seed_attempt_turns WHERE attempt_id='closed-claim'",[],|row|row.get(0))?;
            assert_eq!(serde_json::from_str::<serde_json::Value>(&json)?["closed_claim"]["outcome_id"], "closed-outcome");
            assert_eq!(serde_json::from_str::<serde_json::Value>(&json)?["closed_claim"]["state"],serde_json::to_value(closed_state)?);
            let proof: AttemptTurnProof = serde_json::from_str(&json)?;
            assert!(proof.turn_keys.is_empty());
            // After v130 the same closed relation is derived from the owned
            // Attempt and Outcome, without acquiring any resumable Turn edge.
            assert_eq!(attempt_turn::observe(tx,Some(&scope()),&attempt,None)?, proof);
            attempt_turn::observe(tx,Some(&scope()),&attempt,Some(&proof))?;
            let mut reopened = attempt.clone(); reopened.state = ExecutionAttemptState::Open;
            assert!(attempt_turn::observe(tx,Some(&scope()),&reopened,Some(&proof)).is_err());
            let mut changed = attempt.clone(); changed.admitted_fences.source_revision += 1;
            assert!(attempt_turn::observe(tx,None,&changed,None).is_err());
            let original_queue: String = tx.query_row("SELECT payload_json FROM queue_entries WHERE message_id='closed-source'",[],|row|row.get(0))?;
            tx.execute("UPDATE queue_entries SET status='dequeued',payload_json=json_set(payload_json,'$.status','dequeued') WHERE message_id='closed-source'",[])?;
            assert!(attempt_turn::observe(tx,None,&attempt,None).is_err());
            tx.execute("UPDATE queue_entries SET status=?1,payload_json=?2 WHERE message_id='closed-source'",
                params![serde_json::to_value(&status)?.as_str(),original_queue])?;
            let original_state: String = tx.query_row("SELECT payload_json FROM agent_states WHERE agent_id='agent-a'",[],|row|row.get(0))?;
            tx.execute("UPDATE agent_states SET payload_json=json_set(payload_json,'$.current_turn_id','never-installed') WHERE agent_id='agent-a'",[])?;
            assert!(attempt_turn::observe(tx,None,&attempt,None).is_err());
            tx.execute("UPDATE agent_states SET payload_json=?1 WHERE agent_id='agent-a'",[original_state])?;
            let original_outcome: String = tx.query_row("SELECT payload_json FROM execution_protocol_outcomes WHERE outcome_id='closed-outcome'",[],|row|row.get(0))?;
            tx.execute("DELETE FROM execution_protocol_outcomes WHERE outcome_id='closed-outcome'",[])?;
            assert!(attempt_turn::observe(tx,None,&attempt,None).is_err());
            tx.execute("INSERT INTO execution_protocol_outcomes(agent_id,outcome_id,attempt_id,payload_json,identity_incarnation,input_evidence_revision) VALUES('agent-a','closed-outcome','closed-claim',?1,?2,1)",params![original_outcome,scope().identity_incarnation])?;
            let mut turn = TurnRecord::new("agent-a","never-installed",1);
            turn.current_work_item_id = Some("closed-work".into());
            turn.owner = Some(crate::types::TurnOwner::WorkItem { work_item_id:"closed-work".into() });
            upsert_turn_record_tx(tx,&turn)?;
            canonical_input::write_tx(tx, &scope(), &Key::new(Family::Turn, &turn.turn_id))?;
            assert!(attempt_turn::observe(tx,Some(&scope()),&attempt,None).is_err());
            Ok(())
        })?;
        }
    }
    Ok(())
}

#[test]
fn legacy_fixed_boundary_freezes_claim_only_relation() -> Result<()> {
    let (_dir, db) = legacy(|tx| {
        // Reuse the canonical fixture through an explicit fixed-boundary setup:
        // absence of a materialized Turn is qualified by the actual Open claim.
        let mut source = message("legacy-claim");
        source.turn_id = Some("legacy-hint".into());
        let (source, _) = append_message_tx(tx, &source)?;
        let mut state = AgentState::new("agent-a");
        state.status = crate::types::AgentStatus::AwakeRunning;
        state.current_run_id = Some("legacy-run".into());
        upsert_agent_state_tx(tx, &state)?;
        crate::runtime_db::repositories::upsert_queue_entry_tx(
            tx,
            &crate::types::QueueEntryRecord {
                message_id: source.id.clone(),
                agent_id: "agent-a".into(),
                priority: Priority::Normal,
                status: crate::types::QueueEntryStatus::Dequeued,
                created_at: time(),
                updated_at: time(),
            },
        )?;
        use crate::domain::execution_protocol::*;
        store_attempt(
            tx,
            &ExecutionAttempt {
                input_projection: None,
                attempt_id: "legacy-attempt".into(),
                agent_id: "agent-a".into(),
                source_message_id: Some(source.id.clone()),
                source: ExecutionSource {
                    identity: ExecutionSourceIdentity::QueueMessage {
                        message_id: source.id.clone(),
                    },
                    generation: source.message_seq.unwrap(),
                },
                binding: ExecutionBinding::Conversation {
                    interaction_id: source.id,
                },
                provenance: ExecutionProvenance {
                    origin: ExecutionOrigin::Operator,
                    trust: ExecutionTrust::OperatorInstruction,
                    priority: ExecutionPriority::Normal,
                    correlation_id: None,
                    causation_id: None,
                },
                admitted_fences: AdmittedFences {
                    source_revision: source.message_seq.unwrap(),
                    work_item_source_revision: None,
                    work_item_generation: None,
                    rejoin: None,
                    agent_control_revision: 1,
                    host_registry_revision: 1,
                },
                state: ExecutionAttemptState::Open,
                run_id: None,
                turn_id: Some("legacy-hint".into()),
                recovery_of_attempt_id: None,
                terminal_outcome_id: None,
                admitted_at: time().to_rfc3339(),
                terminal_at: None,
            },
        )
    })?;
    db.transaction(|tx| {
        let current = current(prepare_input_evidence_snapshot_tx(
            tx,
            &scope(),
            &request(InputWindowSelector::GlobalTurns, 12),
        )?);
        assert!(current
            .resident
            .capture()?
            .records
            .iter()
            .any(
                |r| r.locator.key == Key::new(Family::Attempt, "legacy-attempt")
                    && r.attempt_turn_keys == Some(BTreeSet::new())
            ));
        Ok(())
    })
}

#[test]
fn explicit_absent_execution_work_survives_snapshot_and_request_capture() -> Result<()> {
    use crate::runtime::resident_input_evidence::ObservedWorkExecution;

    let (_directory, db) = fresh()?;
    let work_key = Key::new(Family::WorkExecution, "not-yet-registered-work");
    db.transaction(|tx| {
        let mut source = message("accepted-source-with-new-work");
        source.work_item_id = Some(work_key.id.clone());
        let (saved, inserted) = append_message_tx(tx, &source)?;
        assert!(inserted);
        register_committed_input_evidence_tx(
            tx,
            &scope(),
            &[CanonicalInputEvidence::Message(saved)],
        )?;
        Ok(())
    })?;
    // No Message or Work body is selected: only the exact negative root proves
    // that RegisterWorkItem is permitted, so both trim paths must retain it.
    let wanted = InputEvidenceLoadRequest {
        query: None,
        selected_completion_brief_ids: Default::default(),
        interrupted_sources: Default::default(),
        windows: Vec::new(),
        mandatory_roots: BTreeSet::from([work_key.clone()]),
        record_limit: 16,
        byte_limit: 16 * 1024,
    };
    let snapshot =
        current(db.transaction(|tx| prepare_input_evidence_snapshot_tx(tx, &scope(), &wanted))?);
    assert!(matches!(
        snapshot
            .resident
            .capture()?
            .execution_work_item(&work_key.id)?,
        ObservedWorkExecution::Absent
    ));
    let captured = snapshot.resident.capture_for_request(&wanted)?;
    assert!(captured.records.is_empty());
    assert!(captured.unavailable.contains(&work_key));
    drop(snapshot);
    assert!(matches!(
        captured.execution_work_item(&work_key.id)?,
        ObservedWorkExecution::Absent
    ));
    assert!(captured.execution_work_item("unobserved-work").is_err());
    Ok(())
}

#[test]
fn explicit_interrupted_source_request_keeps_all_candidates_and_rejects_missing_body() -> Result<()>
{
    use crate::runtime::resident_input_evidence::InputEvidenceReadError;

    let (_directory, db) = fresh()?;
    let original = claim_only_attempt(&db)?;
    interrupt_claim(&db, original.clone())?;
    let mut second = original;
    second.attempt_id = "second-claim-attempt".into();
    second.admitted_at = (time() + chrono::Duration::seconds(1)).to_rfc3339();
    db.transaction(|tx| {
        let mut state = AgentState::new("agent-a");
        state.status = crate::types::AgentStatus::AwakeRunning;
        state.current_run_id = Some("claim-run".into());
        upsert_agent_state_tx(tx, &state)?;
        crate::runtime_db::repositories::upsert_queue_entry_tx(
            tx,
            &crate::types::QueueEntryRecord {
                message_id: "claim-source".into(),
                agent_id: "agent-a".into(),
                priority: Priority::Normal,
                status: crate::types::QueueEntryStatus::Dequeued,
                created_at: time(),
                updated_at: time(),
            },
        )?;
        store_attempt(tx, &second)?;
        // Queue consumption advances this Message's canonical projection too.
        let source_key = Key::new(Family::Message, "claim-source");
        let source = decode_canonical(
            &source_key,
            &payload_on(tx, "agent-a", &source_key)?.context("fixture claim source")?,
            None,
        )?;
        register_committed_input_evidence_tx(
            tx,
            &scope(),
            &[source, CanonicalInputEvidence::Attempt(second.clone())],
        )?;
        Ok(())
    })?;
    db.transaction(|tx| {
        use crate::domain::execution_protocol::{ConversationOutcome, ExecutionOutcome, ExecutionOutcomeRecord};
        let outcome = ExecutionOutcomeRecord {
            outcome_id: "second-interruption".into(), attempt_id: second.attempt_id.clone(),
            outcome: ExecutionOutcome::Conversation(ConversationOutcome::Interrupted { reason: "second interruption".into() }),
            created_at: time().to_rfc3339(),
        };
        second.state = crate::domain::execution_protocol::ExecutionAttemptState::Interrupted;
        second.terminal_at = Some(time().to_rfc3339());
        second.terminal_outcome_id = Some(outcome.outcome_id.clone());
        store_attempt(tx, &second)?;
        tx.execute("INSERT INTO execution_protocol_outcomes(agent_id,outcome_id,attempt_id,payload_json) VALUES(?1,?2,?3,?4)",
            params![second.agent_id, outcome.outcome_id, outcome.attempt_id, serde_json::to_string(&outcome)?])?;
        register_committed_input_evidence_tx(tx, &scope(), &[
            CanonicalInputEvidence::Attempt(second.clone()), CanonicalInputEvidence::Outcome(outcome),
        ])?;
        Ok(())
    })?;
    let wanted = InputEvidenceLoadRequest {
        query: None,
        windows: Vec::new(),
        mandatory_roots: BTreeSet::from([Key::new(Family::Message, "claim-source")]),
        selected_completion_brief_ids: Default::default(),
        interrupted_sources: BTreeSet::from(["claim-source".into()]),
        record_limit: 32,
        byte_limit: 256 * 1024,
    };
    let snapshot =
        current(db.transaction(|tx| prepare_input_evidence_snapshot_tx(tx, &scope(), &wanted))?);
    let captured = snapshot.resident.capture_for_request(&wanted)?;
    assert_eq!(
        captured
            .execution_interrupted_attempts_for_source("claim-source")?
            .len(),
        2
    );
    assert!(captured
        .lookup(&Key::new(Family::Attempt, "claim-attempt"))?
        .is_some());
    assert!(captured
        .lookup(&Key::new(Family::Attempt, "second-claim-attempt"))?
        .is_some());

    // Model a selected partial domain with the same complete metadata. Without
    // an explicit source request, only the newest attempt is a required body.
    let partial = ResidentInputEvidence::bootstrap(
        scope(),
        captured
            .records
            .iter()
            .filter(|record| record.locator.key != Key::new(Family::Attempt, "claim-attempt"))
            .cloned()
            .collect(),
        InputEvidenceCoverage {
            selected_completion_brief_ids: Default::default(),
            completion_source_observations: Default::default(),
            recovery_source_absences: Default::default(),
            replay_source_absences: Default::default(),
            recovery_lineage_messages: Default::default(),
            execution: captured.execution.clone(),
            windows: Vec::new(),
            mandatory_roots: wanted.mandatory_roots.clone(),
            turn_transcript_keys: captured.turn_transcript_keys.clone(),
            message_turn_keys: captured.message_turn_keys.as_ref().clone(),
            unavailable: BTreeSet::new(),
            record_limit: 32,
            byte_limit: 256 * 1024,
        },
    )?;
    let error = partial.capture_for_request(&wanted).unwrap_err();
    assert!(
        matches!(error.downcast_ref::<InputEvidenceReadError>(),
        Some(InputEvidenceReadError::NeedsPreparation(key)) if key == &Key::new(Family::Attempt, "claim-attempt")),
        "{error:#}"
    );
    let mut unobserved = wanted;
    unobserved.interrupted_sources = BTreeSet::from(["unprepared-source".into()]);
    assert!(partial.capture_for_request(&unobserved).is_err());
    Ok(())
}

fn provider_lineage_recovery(id: &str, source: &str, turn: &str) -> MessageEnvelope {
    let mut message = MessageEnvelope::new(
        "agent-a",
        MessageKind::InternalFollowup,
        MessageOrigin::System {
            subsystem: "model_lineage_recovery".into(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Next,
        MessageBody::Text {
            text: "continue provider input".into(),
        },
    )
    .with_admission(
        crate::types::MessageDeliverySurface::RuntimeSystem,
        crate::types::AdmissionContext::RuntimeOwned,
    );
    message.id = id.into();
    message.created_at = time();
    message.causation_id = Some(source.into());
    message
        .source_refs
        .insert("source_message_id".into(), source.into());
    message
        .source_refs
        .insert("source_turn_id".into(), turn.into());
    message.metadata = Some(serde_json::json!({"provider_recovery": {
        "fallback_model_ref":"anthropic/claude-sonnet-4-6", "source_message_id":source,
        "source_turn_id":turn, "source_terminal_kind":"deferred_to_fallback", "source_round":1
    }}));
    message
}

fn install_provider_lineage(tx: &Transaction<'_>) -> Result<MessageEnvelope> {
    install_provider_lineage_with_legacy_outcome(tx, false)
}

fn install_provider_lineage_with_legacy_outcome(
    tx: &Transaction<'_>,
    legacy_outcome: bool,
) -> Result<MessageEnvelope> {
    install_provider_lineage_chain(tx, 2, legacy_outcome, 0, None)
}

fn install_provider_lineage_chain(
    tx: &Transaction<'_>,
    hops: usize,
    legacy_outcome: bool,
    terminal_mismatches: usize,
    last_source_ref: Option<&str>,
) -> Result<MessageEnvelope> {
    use crate::domain::execution_protocol::*;
    let mut first = message("lineage-original");
    first.turn_id = Some("lineage-turn-0".into());
    let mut chain = vec![first];
    for index in 1..=hops {
        let mut recovery = provider_lineage_recovery(
            &format!("lineage-recovery-{index}"),
            &chain[index - 1].id,
            &format!("lineage-turn-{}", index - 1),
        );
        if index < hops {
            recovery.turn_id = Some(format!("lineage-turn-{index}"));
        }
        if index > hops - terminal_mismatches {
            recovery.metadata.as_mut().context("fixture metadata")?["provider_recovery"]
                ["source_terminal_kind"] = serde_json::json!("provider_failed_needs_recovery");
        }
        if let Some(source_ref) = last_source_ref.filter(|_| index == hops) {
            recovery
                .source_refs
                .insert("source_message_id".into(), source_ref.into());
        }
        chain.push(recovery);
    }
    let messages = chain
        .into_iter()
        .map(|message| append_message_tx(tx, &message).map(|(stored, _)| stored))
        .collect::<Result<Vec<_>>>()?;
    let mut evidence = messages
        .iter()
        .cloned()
        .map(CanonicalInputEvidence::Message)
        .collect::<Vec<_>>();
    for (index, source) in messages.iter().take(hops).enumerate() {
        let turn_id = format!("lineage-turn-{index}");
        let run_id = format!("lineage-run-{index}");
        let mut turn = TurnRecord::new("agent-a", &turn_id, index as u64 + 1);
        turn.run_id = Some(run_id.clone());
        turn.owner = Some(TurnOwner::AgentLifecycle {
            agent_id: "agent-a".into(),
        });
        turn.trigger = Some(crate::types::TurnTriggerSummary::from_message(source));
        turn.input_message_ids = vec![source.id.clone()];
        turn.terminal = Some(crate::types::TurnTerminalSummary {
            kind: crate::types::TurnTerminalKind::DeferredToFallback,
            reason: None,
            no_brief_reason: None,
            completed_at: time(),
            duration_ms: 1,
        });
        upsert_turn_record_tx(tx, &turn)?;
        let attempt_id = format!("lineage-attempt-{index}");
        let outcome_id = format!("lineage-outcome-{index}");
        let attempt = ExecutionAttempt {
            input_projection: None,
            attempt_id: attempt_id.clone(),
            agent_id: "agent-a".into(),
            source_message_id: Some(source.id.clone()),
            source: ExecutionSource {
                identity: if index == 0 {
                    ExecutionSourceIdentity::QueueMessage {
                        message_id: source.id.clone(),
                    }
                } else {
                    ExecutionSourceIdentity::RuntimeRecovery {
                        recovery_id: source.id.clone(),
                    }
                },
                generation: source.message_seq.unwrap(),
            },
            binding: ExecutionBinding::AgentLifecycle {
                agent_id: "agent-a".into(),
            },
            provenance: ExecutionProvenance {
                origin: if index == 0 {
                    ExecutionOrigin::Operator
                } else {
                    ExecutionOrigin::RuntimeRecovery
                },
                trust: if index == 0 {
                    ExecutionTrust::OperatorInstruction
                } else {
                    ExecutionTrust::RuntimeInstruction
                },
                priority: ExecutionPriority::Normal,
                correlation_id: None,
                causation_id: source.causation_id.clone(),
            },
            admitted_fences: AdmittedFences {
                source_revision: source.message_seq.unwrap(),
                work_item_source_revision: None,
                work_item_generation: None,
                rejoin: None,
                agent_control_revision: 1,
                host_registry_revision: 1,
            },
            state: ExecutionAttemptState::Interrupted,
            run_id: Some(run_id),
            turn_id: Some(turn_id),
            recovery_of_attempt_id: (index == 1).then(|| "lineage-attempt-0".into()),
            terminal_outcome_id: Some(outcome_id.clone()),
            admitted_at: time().to_rfc3339(),
            terminal_at: Some(time().to_rfc3339()),
        };
        let outcome = ExecutionOutcomeRecord {
            outcome_id,
            attempt_id,
            outcome: if legacy_outcome && index == 0 {
                ExecutionOutcome::WorkItem(WorkItemOutcome::Interrupted {
                    reason: "provider failed".into(),
                })
            } else {
                ExecutionOutcome::Conversation(ConversationOutcome::Interrupted {
                    reason: "provider failed".into(),
                })
            },
            created_at: time().to_rfc3339(),
        };
        let payload = if legacy_outcome && index == 0 {
            let mut legacy = serde_json::to_value(&outcome)?;
            legacy["outcome"]["outcome"] =
                serde_json::json!({"kind":"needs_repair","repair_id":"provider failed"});
            legacy.to_string()
        } else {
            serde_json::to_string(&outcome)?
        };
        store_attempt(tx, &attempt)?;
        tx.execute("INSERT INTO execution_protocol_outcomes(agent_id,outcome_id,attempt_id,payload_json) VALUES(?1,?2,?3,?4)",
                params![attempt.agent_id, outcome.outcome_id, outcome.attempt_id, payload])?;
        evidence.extend([
            CanonicalInputEvidence::Turn(
                ContextDurableRead::new(tx, "agent-a")
                    .turn_by_id(&turn.turn_id)?
                    .context("fixture Turn")?,
            ),
            CanonicalInputEvidence::Attempt(attempt),
            CanonicalInputEvidence::Outcome(outcome),
        ]);
    }
    register_committed_input_evidence_tx(tx, &scope(), &evidence)?;
    Ok(messages[hops].clone())
}

fn provider_lineage_fixture() -> Result<(tempfile::TempDir, RuntimeDb, MessageEnvelope)> {
    let (directory, db) = fresh()?;
    let latest = db.transaction(install_provider_lineage)?;
    Ok((directory, db, latest))
}

fn provider_lineage_request(latest: &MessageEnvelope) -> InputEvidenceLoadRequest {
    InputEvidenceLoadRequest {
        query: None,
        windows: Vec::new(),
        mandatory_roots: BTreeSet::from([Key::new(Family::Message, &latest.id)]),
        selected_completion_brief_ids: Default::default(),
        interrupted_sources: BTreeSet::from([latest.id.clone()]),
        record_limit: 64,
        byte_limit: 1024 * 1024,
    }
}

#[test]
fn provider_lineage_missing_assignment_distinguishes_current_and_historical_sources() -> Result<()>
{
    let (_directory, db, latest) = provider_lineage_fixture()?;
    let previous = db.transaction(|tx| {
        assert_eq!(
            tx.execute(
                "DELETE FROM conversation_input_assignments
                 WHERE agent_id='agent-a' AND message_id='lineage-original'",
                [],
            )?,
            1
        );
        Ok(ContextDurableRead::new(tx, "agent-a")
            .message_by_id("lineage-recovery-1")?
            .context("fixture recovery source")?)
    })?;
    let wanted = provider_lineage_request(&latest);
    let captured =
        current(db.transaction(|tx| prepare_input_evidence_snapshot_tx(tx, &scope(), &wanted))?)
            .resident
            .capture()?;
    assert_eq!(
        captured.recovery_source_absences["lineage-recovery-1"].stop,
        Some(RecoveryBranchStop::UnprovenSource)
    );
    assert!(captured
        .lookup(&Key::new(Family::Message, &latest.id))?
        .is_some());

    let error = db
        .transaction(|tx| {
            prepare_input_evidence_snapshot_tx(tx, &scope(), &provider_lineage_request(&previous))
        })
        .err()
        .context("a current unproven source must not qualify")?;
    assert!(matches!(
        error.downcast_ref::<InputEvidenceSnapshotError>(),
        Some(InputEvidenceSnapshotError::UnprovenCurrentRecoverySource {
            agent_id, incarnation: 1, message_id
        }) if agent_id == "agent-a" && message_id == "lineage-recovery-1"
    ));
    Ok(())
}

#[test]
fn provider_lineage_terminal_mismatch_uses_the_proven_durable_turn() -> Result<()> {
    let (_directory, db, _) = provider_lineage_fixture()?;
    let incoming = db.transaction(|tx| {
        let mut incoming = provider_lineage_recovery(
            "lineage-terminal-mismatch",
            "lineage-recovery-1",
            "lineage-turn-1",
        );
        incoming.metadata.as_mut().context("fixture metadata")?["provider_recovery"]
            ["source_terminal_kind"] = serde_json::json!("provider_failed_needs_recovery");
        let (incoming, _) = append_message_tx(tx, &incoming)?;
        register_committed_input_evidence_tx(
            tx,
            &scope(),
            &[CanonicalInputEvidence::Message(incoming.clone())],
        )?;
        Ok(incoming)
    })?;
    let wanted = provider_lineage_request(&incoming);
    let captured =
        current(db.transaction(|tx| prepare_input_evidence_snapshot_tx(tx, &scope(), &wanted))?)
            .resident
            .capture()?;
    let protocol = captured
        .execution_state_if_initialized()?
        .context("fixture protocol")?;
    let resolved =
        crate::runtime::provider_recovery::resolve_from_captured(&captured, &incoming, &protocol)?;
    assert_eq!(resolved.predecessor.attempt_id, "lineage-attempt-1");
    assert_eq!(resolved.root_message.id, "lineage-original");
    Ok(())
}

#[test]
fn provider_lineage_depth_65_keeps_the_qualified_prefix_on_cold_reads() -> Result<()> {
    let (_directory, db) = fresh()?;
    let latest = db.transaction(|tx| install_provider_lineage_chain(tx, 65, false, 8, None))?;
    let mut wanted = provider_lineage_request(&latest);
    wanted.record_limit = 512;
    wanted.byte_limit = 4 * 1024 * 1024;
    let prepare = || db.transaction(|tx| prepare_input_evidence_snapshot_tx(tx, &scope(), &wanted));
    let load = || db.transaction(|tx| load_input_evidence_snapshot_tx(tx, &scope(), &wanted));
    for result in [prepare()?, load()?] {
        let captured = current(result).resident.capture_for_request(&wanted)?;
        assert_eq!(
            captured.recovery_source_absences["lineage-recovery-1"].stop,
            Some(RecoveryBranchStop::ProviderLineageDepth(65))
        );
        assert_eq!(
            captured.message_turn_keys["lineage-recovery-1"].as_deref(),
            Some("lineage-turn-1")
        );
        assert!(captured
            .lookup(&Key::new(Family::Message, &latest.id))?
            .is_some());
        assert!(!captured.execution.sources.contains_key("lineage-original"));
    }
    Ok(())
}

#[test]
fn provider_lineage_reference_limit_does_not_relax_ordinary_references() -> Result<()> {
    let (_directory, db, latest) = provider_lineage_fixture()?;
    let (at_limit, beyond_limit) = db.transaction(|tx| {
        let mut previous = latest.id.clone();
        let mut messages = Vec::new();
        for depth in 1..=MAX_DEPTH + 1 {
            let task_id = format!("reply-task-{depth}");
            let mut reply = message(&format!("reply-message-{depth}"));
            reply.kind = MessageKind::TaskResult;
            reply.origin = MessageOrigin::Task {
                task_id: task_id.clone(),
            };
            reply.task_id = Some(task_id.clone());
            reply.authority_class = AuthorityClass::RuntimeInstruction;
            reply = reply.with_admission(
                crate::types::MessageDeliverySurface::TaskRejoin,
                crate::types::AdmissionContext::RuntimeOwned,
            );
            reply.metadata = Some(serde_json::json!({
                "task_id": task_id,
                "task_kind": "agent_message_wait",
                "task_status": "completed",
                "task_detail": {"reply_content_source": "original_message", "message_id": previous}
            }));
            assert_eq!(
                crate::wake_contract::agent_message_reply_reference(&reply),
                Some(previous.as_str())
            );
            let (reply, _) = append_message_tx(tx, &reply)?;
            previous.clone_from(&reply.id);
            messages.push(CanonicalInputEvidence::Message(reply));
        }
        register_committed_input_evidence_tx(tx, &scope(), &messages)?;
        Ok((
            format!("reply-message-{MAX_DEPTH}"),
            format!("reply-message-{}", MAX_DEPTH + 1),
        ))
    })?;
    let mut wanted = provider_lineage_request(&latest);
    wanted.record_limit = 512;
    wanted.mandatory_roots = BTreeSet::from([Key::new(Family::Message, at_limit)]);
    let captured =
        current(db.transaction(|tx| prepare_input_evidence_snapshot_tx(tx, &scope(), &wanted))?)
            .resident
            .capture()?;
    assert_eq!(
        captured.recovery_source_absences[&latest.id].stop,
        Some(RecoveryBranchStop::ReferenceDepth(MAX_DEPTH + 1))
    );
    assert!(captured
        .lookup(&Key::new(Family::Message, &latest.id))?
        .is_some());

    wanted.mandatory_roots = BTreeSet::from([Key::new(Family::Message, beyond_limit)]);
    let error = db
        .transaction(|tx| prepare_input_evidence_snapshot_tx(tx, &scope(), &wanted))
        .err()
        .context("a non-recovery reference at depth 65 must still fail")?;
    assert!(matches!(
        error.downcast_ref::<InputEvidenceSnapshotError>(),
        Some(InputEvidenceSnapshotError::ResourceExhausted(
            "reference depth"
        ))
    ));
    Ok(())
}

#[path = "input_evidence_retired_outcome_upgrade_tests.rs"]
mod retired_outcome_upgrade_tests;

#[test]
fn cold_multihop_provider_lineage_prepares_complete_sources_without_history_windows() -> Result<()>
{
    let (_directory, db, latest) = provider_lineage_fixture()?;
    let transcripts = db.transaction(|tx| {
        let mut keys = BTreeMap::new();
        for turn_id in ["lineage-turn-0", "lineage-turn-1"] {
            let entry = TranscriptEntry::new(
                "agent-a",
                TranscriptEntryKind::AssistantRound,
                Some(1),
                None,
                serde_json::json!({"turn_id": turn_id}),
            );
            let actual = append_transcript_entry_tx(tx, &entry)?.0;
            keys.insert(
                turn_id.to_owned(),
                BTreeSet::from([Key::new(Family::Transcript, &actual.id)]),
            );
            register_committed_input_evidence_tx(
                tx,
                &scope(),
                &[CanonicalInputEvidence::Transcript(actual)],
            )?;
        }
        Ok(keys)
    })?;
    let wanted = provider_lineage_request(&latest);
    // No old resident/previous request is carried into this fresh SQLite view.
    let snapshot =
        current(db.transaction(|tx| prepare_input_evidence_snapshot_tx(tx, &scope(), &wanted))?);
    let captured = snapshot.resident.capture()?;
    assert!(captured.execution.sources.contains_key("lineage-original"));
    assert!(captured
        .execution
        .sources
        .contains_key("lineage-recovery-1"));
    assert!(captured
        .lookup(&Key::new(Family::Attempt, "lineage-attempt-0"))?
        .is_some());
    let protocol = captured
        .execution_state_if_initialized()?
        .context("fixture protocol")?;
    let resolved =
        crate::runtime::provider_recovery::resolve_from_captured(&captured, &latest, &protocol)?;
    assert_eq!(resolved.predecessor.attempt_id, "lineage-attempt-1");
    assert_eq!(resolved.root_message.id, "lineage-original");
    assert_eq!(captured.turn_transcript_keys, transcripts);
    for turn in &resolved.source_turns {
        assert_eq!(
            captured
                .transcripts_for_turns(std::slice::from_ref(&turn.turn_id))?
                .len(),
            1,
        );
    }
    // Reading an already-prepared namespace also follows the same finite graph.
    let loaded =
        current(db.transaction(|tx| load_input_evidence_snapshot_tx(tx, &scope(), &wanted))?);
    assert!(loaded
        .resident
        .capture()?
        .execution
        .sources
        .contains_key("lineage-original"));
    Ok(())
}

#[test]
fn historical_interrupted_attempts_do_not_own_input_bootstrap() -> Result<()> {
    let (_directory, db, latest) = provider_lineage_fixture()?;
    // Interrupted historical Attempts without an owning generation cannot
    // promote an otherwise qualified Turn into bootstrap/recovery evidence.
    db.connection()?.execute(
        "UPDATE execution_protocol_attempts
            SET identity_incarnation=NULL,input_evidence_revision=NULL,input_evidence_birth_seq=NULL
          WHERE json_extract(payload_json,'$.source_message_id') IN ('lineage-original','lineage-recovery-1')",
        [],
    )?;
    let policy = request(InputWindowSelector::GlobalTurns, 1);
    for prepare in [true, false] {
        let snapshot = current(db.transaction(|tx| {
            if prepare {
                prepare_input_evidence_snapshot_tx(tx, &scope(), &policy)
            } else {
                load_input_evidence_snapshot_tx(tx, &scope(), &policy)
            }
        })?);
        let captured = snapshot.resident.capture()?;
        assert!(captured.execution.open_attempt_ids.is_empty());
        assert!(captured.execution.sources.is_empty());
        assert!(captured
            .lookup(&Key::new(Family::Turn, "lineage-turn-1"))?
            .is_some());
        assert!(!captured.records.iter().any(|record| matches!(
            record.record,
            PreparedInputEvidence::Attempt(_) | PreparedInputEvidence::Outcome(_)
        )));
    }
    // An explicitly selected predecessor still requires scoped metadata;
    // ordinary history windows did not acquire or qualify this Attempt.
    let mut recovery = provider_lineage_request(&latest);
    recovery
        .mandatory_roots
        .insert(Key::new(Family::Attempt, "lineage-attempt-0"));
    assert!(db
        .transaction(|tx| { prepare_input_evidence_snapshot_tx(tx, &scope(), &recovery) })
        .is_err());
    Ok(())
}

#[test]
fn open_attempt_still_owns_input_bootstrap_without_a_pending_message() -> Result<()> {
    let (_directory, db) = fresh()?;
    let attempt = claim_only_attempt(&db)?;
    let mut policy = request(InputWindowSelector::GlobalTurns, 0);
    policy.windows.clear();
    let captured =
        current(db.transaction(|tx| prepare_input_evidence_snapshot_tx(tx, &scope(), &policy))?)
            .resident
            .capture()?;
    assert!(captured
        .execution
        .open_attempt_ids
        .contains(&attempt.attempt_id));
    assert!(captured
        .lookup(&Key::new(Family::Attempt, &attempt.attempt_id))?
        .is_some());
    assert!(captured
        .lookup(&Key::new(Family::Message, "claim-source"))?
        .is_some());
    Ok(())
}

#[test]
fn multihop_provider_lineage_missing_body_is_not_an_empty_candidate_set() -> Result<()> {
    let (_directory, db, latest) = provider_lineage_fixture()?;
    db.connection()?.execute(
        "DELETE FROM execution_protocol_outcomes WHERE outcome_id='lineage-outcome-0'",
        [],
    )?;
    let error = db
        .transaction(|tx| {
            prepare_input_evidence_snapshot_tx(tx, &scope(), &provider_lineage_request(&latest))
        })
        .unwrap_err();
    let expected_scope = scope();
    assert!(
        matches!(
            error.downcast_ref::<InputEvidenceSnapshotError>(),
            Some(InputEvidenceSnapshotError::StrictReferenceMissingWithoutTombstone {
                agent_id,
                incarnation,
                evidence_id,
            }) if agent_id == &expected_scope.agent_id
                && *incarnation == expected_scope.identity_incarnation
                && evidence_id == "outcome:lineage-outcome-0"
        ),
        "{error:#?}"
    );
    Ok(())
}

#[test]
fn multihop_provider_lineage_requires_actual_assignment_and_does_not_adopt_old_body() -> Result<()>
{
    let (_directory, db, latest) = provider_lineage_fixture()?;
    db.connection()?.execute(
        "DELETE FROM conversation_input_assignments WHERE message_id='lineage-original'",
        [],
    )?;
    let captured = current(db.transaction(|tx| {
        prepare_input_evidence_snapshot_tx(tx, &scope(), &provider_lineage_request(&latest))
    })?)
    .resident
    .capture()?;
    assert_eq!(
        captured.recovery_source_absences["lineage-recovery-1"].stop,
        Some(RecoveryBranchStop::UnprovenSource)
    );
    assert!(!captured.execution.sources.contains_key("lineage-original"));
    let (_directory, db, latest) = provider_lineage_fixture()?;
    db.connection()?.execute(
        "UPDATE messages SET identity_incarnation=NULL,input_evidence_revision=NULL,
         input_evidence_birth_seq=NULL WHERE agent_id='agent-a' AND evidence_id='lineage-original'",
        [],
    )?;
    // The independently selected Attempt has a strict reference to the
    // predecessor Attempt and its source; stopping the recovery edge does
    // not waive that requirement or qualify the historical body.
    let error = db
        .transaction(|tx| {
            prepare_input_evidence_snapshot_tx(tx, &scope(), &provider_lineage_request(&latest))
        })
        .err()
        .context("unqualified body required by the Attempt closure")?;
    assert!(matches!(
        error.downcast_ref::<InputEvidenceSnapshotError>(),
        Some(InputEvidenceSnapshotError::NeedsPreparation(id)) if id == "lineage-original"
    ));
    let adopted = canonical_input::revision_on(
        &db.connection()?,
        &scope(),
        &Key::new(Family::Message, "lineage-original"),
    )?
    .is_some();
    assert!(!adopted);
    Ok(())
}

#[test]
fn malformed_provider_lineage_provenance_never_names_hydration_roots() -> Result<()> {
    let (_directory, db) = fresh()?;
    let latest = db.transaction(|tx| {
        install_provider_lineage_chain(tx, 2, false, 0, Some("unqualified-unrelated-history"))
    })?;
    let snapshot = current(db.transaction(|tx| {
        prepare_input_evidence_snapshot_tx(tx, &scope(), &provider_lineage_request(&latest))
    })?);
    let captured = snapshot.resident.capture()?;
    assert!(!captured
        .execution
        .sources
        .contains_key("unqualified-unrelated-history"));
    assert!(!captured
        .records
        .iter()
        .any(|record| record.locator.key.id == "unqualified-unrelated-history"));
    let protocol = captured
        .execution_state_if_initialized()?
        .context("fixture protocol")?;
    assert!(crate::runtime::provider_recovery::resolve_from_captured(
        &captured, &latest, &protocol
    )
    .is_err());
    Ok(())
}

fn claim_only_replay_fixture() -> (MessageEnvelope, TurnRecord) {
    let mut input = message("claim-only-replay-input");
    input.turn_id = Some("turn-never-started".into());
    let mut replay = TurnRecord::new("agent-a", "turn-actual-replay", 2);
    replay.trigger = Some(crate::types::TurnTriggerSummary::from_message(&input));
    replay.input_message_ids = vec![input.id.clone()];
    replay.replay = Some(crate::types::TurnReplayProvenance {
        source_message_id: input.id.clone(),
        source_turn_id: "turn-never-started".into(),
        reason: "interrupted_queue_claim_reentry".into(),
        prior_terminal: None,
    });
    (input, replay)
}

#[test]
fn claim_only_replay_does_not_require_an_unstarted_turn_hint_after_restart() -> Result<()> {
    let (_directory, db) = legacy(|tx| {
        let (input, replay) = claim_only_replay_fixture();
        append_message_tx(tx, &input)?;
        upsert_turn_record_tx(tx, &replay)
    })?;
    let selection = request(InputWindowSelector::GlobalTurns, 1);
    let resident =
        current(db.transaction(|tx| prepare_input_evidence_snapshot_tx(tx, &scope(), &selection))?)
            .resident;
    let captured = resident.capture_for_request(&selection)?;
    assert_eq!(
        captured.message_turn_keys.get("claim-only-replay-input"),
        Some(&Some("turn-actual-replay".into()))
    );
    assert!(captured
        .lookup(&Key::new(Family::Turn, "turn-actual-replay"))?
        .is_some());
    assert!(captured
        .lookup(&Key::new(Family::Turn, "turn-never-started"))
        .is_err());
    let mut strict = selection.clone();
    strict
        .mandatory_roots
        .insert(Key::new(Family::Turn, "turn-never-started"));
    assert!(resident.capture_for_request(&strict).is_err());
    assert!(db
        .transaction(|tx| prepare_input_evidence_snapshot_tx(tx, &scope(), &strict))
        .is_err());
    current(db.transaction(|tx| load_input_evidence_snapshot_tx(tx, &scope(), &selection))?)
        .resident
        .capture_for_request(&selection)?;
    Ok(())
}

#[test]
fn qualified_replay_absence_rejects_changed_parent_locator() -> Result<()> {
    let (_directory, db) = legacy(|tx| {
        let (input, replay) = claim_only_replay_fixture();
        append_message_tx(tx, &input)?;
        upsert_turn_record_tx(tx, &replay)
    })?;
    let captured = current(db.transaction(|tx| {
        prepare_input_evidence_snapshot_tx(
            tx,
            &scope(),
            &request(InputWindowSelector::GlobalTurns, 1),
        )
    })?)
    .resident
    .capture()?;
    let record = captured
        .lookup(&Key::new(Family::Turn, "turn-actual-replay"))?
        .unwrap();
    let proof = db
        .transaction(|tx| replay_source_absence_tx(tx, &scope(), &record))?
        .unwrap();
    let absences = BTreeMap::from([(record.locator.key.id.clone(), proof)]);
    for change in 0..4 {
        let mut changed = record.as_ref().clone();
        match change {
            0 => changed.locator.revision += 1,
            1 => changed.locator.content_digest.push('x'),
            _ => {
                let PreparedInputEvidence::Turn(turn) = &mut changed.record else {
                    unreachable!()
                };
                let replay = turn.replay.as_mut().unwrap();
                if change == 2 {
                    replay.source_turn_id.push('x');
                } else {
                    replay.source_message_id.push('x');
                }
            }
        }
        assert!(replay_references(&changed, &absences).is_err());
    }
    Ok(())
}

#[test]
fn qualified_replay_absence_cannot_hide_missing_attested_turn() -> Result<()> {
    let (_directory, db) = legacy(|tx| {
        let (input, replay) = claim_only_replay_fixture();
        append_message_tx(tx, &input)?;
        upsert_turn_record_tx(tx, &TurnRecord::new("agent-a", "turn-never-started", 1))?;
        upsert_turn_record_tx(tx, &replay)
    })?;
    db.transaction(|tx| {
        prune_input_evidence_for_test_tx(
            tx,
            &scope(),
            &[Key::new(Family::Turn, "turn-never-started")],
        )
    })?;
    let captured = current(db.transaction(|tx| {
        prepare_input_evidence_snapshot_tx(
            tx,
            &scope(),
            &request(InputWindowSelector::GlobalTurns, 1),
        )
    })?)
    .resident
    .capture()?;
    let replay = captured
        .lookup(&Key::new(Family::Turn, "turn-actual-replay"))?
        .context("qualified replay Turn")?;
    assert!(db
        .transaction(|tx| replay_source_absence_tx(tx, &scope(), replay))?
        .is_none());
    let source = Key::new(Family::Turn, "turn-never-started");
    assert!(replay_references(replay, &BTreeMap::new())?.contains(&source));
    assert!(captured.lookup(&source)?.is_none());
    Ok(())
}

#[test]
fn qualified_replay_absence_is_invalidated_by_source_commit() -> Result<()> {
    let (input, replay) = claim_only_replay_fixture();
    let (_directory, db) = legacy(|tx| {
        append_message_tx(tx, &input)?;
        upsert_turn_record_tx(tx, &replay)
    })?;
    let selection = request(InputWindowSelector::GlobalTurns, 1);
    let resident =
        current(db.transaction(|tx| prepare_input_evidence_snapshot_tx(tx, &scope(), &selection))?)
            .resident;
    let old = resident.capture_for_request(&selection)?;
    let delta = db.transaction(|tx| {
        // The first original writer observes absence; a later writer in this
        // same transaction must invalidate it, not merely extend the sidecar.
        let mut delta = register_committed_input_evidence_tx(
            tx,
            &scope(),
            &[CanonicalInputEvidence::Turn(replay.clone())],
        )?;
        assert_eq!(delta.replay_source_absences.len(), 1);
        let source = TurnRecord::new("agent-a", "turn-never-started", 1);
        upsert_turn_record_tx(tx, &source)?;
        let source_delta = register_committed_input_evidence_tx(
            tx,
            &scope(),
            &[CanonicalInputEvidence::Turn(source)],
        )?;
        assert!(source_delta.replay_source_absences.is_empty());
        let source_only = resident
            .with_committed(&source_delta, BTreeSet::new())?
            .unwrap()
            .capture_for_request(&selection)?;
        assert!(source_only
            .lookup(&Key::new(Family::Turn, "turn-never-started"))?
            .is_some());
        super::super::input_evidence_writes::merge_input_evidence_delta(&mut delta, source_delta)?;
        assert!(delta.replay_source_absences.is_empty());
        Ok(delta)
    })?;
    let latest = resident.with_committed(&delta, BTreeSet::new())?.unwrap();
    assert!(latest
        .capture_for_request(&selection)?
        .lookup(&Key::new(Family::Turn, "turn-never-started"))?
        .is_some());
    assert!(old
        .lookup(&Key::new(Family::Turn, "turn-never-started"))
        .is_err());
    assert!(resident
        .capture_for_request(&selection)?
        .lookup(&Key::new(Family::Turn, "turn-never-started"))
        .is_err());
    Ok(())
}

#[test]
fn replay_requalification_with_drifted_created_at_fails_canonical_readback() -> Result<()> {
    let (input, replay) = claim_only_replay_fixture();
    let (_directory, db) = legacy(|tx| {
        append_message_tx(tx, &input)?;
        upsert_turn_record_tx(tx, &replay)
    })?;
    // A second live-clock DTO is not the canonical record SQL stored: the
    // original writer must fail instead of overwriting the stored replay.
    let mut drifted = replay.clone();
    drifted.created_at = drifted.created_at + chrono::Duration::milliseconds(1);
    let error = db
        .transaction(|tx| {
            register_committed_input_evidence_tx(
                tx,
                &scope(),
                &[CanonicalInputEvidence::Turn(drifted.clone())],
            )?;
            Ok(())
        })
        .expect_err("drifted replay must fail canonical readback");
    assert!(error.to_string().contains("canonical SQL readback"));
    // The rolled-back registration leaves no partial qualification behind.
    let selection = request(InputWindowSelector::GlobalTurns, 1);
    let resident =
        current(db.transaction(|tx| prepare_input_evidence_snapshot_tx(tx, &scope(), &selection))?)
            .resident;
    assert!(resident
        .capture_for_request(&selection)?
        .lookup(&Key::new(Family::Turn, "turn-actual-replay"))?
        .is_some());
    Ok(())
}

#[test]
fn committed_input_footprint_borrows_equal_facts_before_single_ack() -> Result<()> {
    let (_home, db) = fresh()?;
    let mut input = message("duplicate-native");
    input.body = MessageBody::Text {
        text: "body".repeat(4096),
    };
    let facts = [
        CanonicalInputEvidence::Message(input.clone()),
        CanonicalInputEvidence::Message(input.clone()),
    ];
    let footprint = committed_input_footprint(&facts)?;
    assert_eq!(footprint.len(), 1);
    assert!(std::ptr::eq(footprint[0], &facts[0]));
    // An equal ID in another family remains a distinct native fact.
    let distinct = [
        facts[0].clone(),
        CanonicalInputEvidence::Turn(TurnRecord::new("agent-a", &input.id, 1)),
        facts[1].clone(),
    ];
    let footprint = committed_input_footprint(&distinct)?;
    assert_eq!(footprint.len(), 2);
    assert!(std::ptr::eq(footprint[1], &distinct[1]));
    db.transaction(|tx| {
        let input = append_message_tx(tx, &input)?.0;
        let facts = [
            CanonicalInputEvidence::Message(input.clone()),
            CanonicalInputEvidence::Message(input.clone()),
        ];
        let delta = register_committed_input_evidence_tx(tx, &scope(), &facts)?;
        assert_eq!(delta.records.len(), 1);
        assert_eq!(delta.records[0].locator.key, facts[0].key());
        let PreparedInputEvidence::Message(actual) = &delta.records[0].record else {
            panic!("native Message ACK changed family");
        };
        assert_eq!(actual, &input);
        Ok(())
    })
}

#[test]
fn committed_input_footprint_rejects_conflicts_in_either_order_and_rolls_back() -> Result<()> {
    let (_home, db) = fresh()?;
    let input = message("conflicting-native");
    let mut changed = input.clone();
    changed.body = MessageBody::Text {
        text: "not the canonical body".into(),
    };
    for reversed in [false, true] {
        let mut facts = [
            CanonicalInputEvidence::Message(input.clone()),
            CanonicalInputEvidence::Message(changed.clone()),
        ];
        if reversed {
            facts.reverse();
        }
        let error = db
            .transaction(|tx| {
                append_message_tx(tx, &input)?;
                register_committed_input_evidence_tx(tx, &scope(), &facts)?;
                Ok(())
            })
            .expect_err("conflicting duplicate facts must roll back their writer");
        assert!(error
            .to_string()
            .contains("conflicting committed input evidence"));
        db.transaction(|tx| {
            assert!(payload_on(tx, "agent-a", &facts[0].key())?.is_none());
            let aliases: i64 = tx.query_row(
                "SELECT COUNT(*) FROM input_evidence_current WHERE agent_id=?1 AND identity_incarnation=?2 AND family=?3 AND record_id=?4",
                params!["agent-a", 1, Family::Message.as_str(), input.id],
                |row| row.get(0),
            )?;
            assert_eq!(aliases, 0);
            Ok(())
        })?;
    }
    Ok(())
}

#[test]
fn qualified_replay_absence_cannot_omit_source_message() -> Result<()> {
    let (_directory, db) = legacy(|tx| {
        let (_, mut replay) = claim_only_replay_fixture();
        replay.trigger = None;
        replay.input_message_ids.clear();
        replay.replay.as_mut().unwrap().source_message_id = "missing-source".into();
        upsert_turn_record_tx(tx, &replay)
    })?;
    assert!(db
        .transaction(|tx| {
            prepare_input_evidence_snapshot_tx(
                tx,
                &scope(),
                &request(InputWindowSelector::GlobalTurns, 1),
            )
        })
        .is_err());
    Ok(())
}

fn unrelated_replay_fixture(canonical_replay: bool) -> Result<(tempfile::TempDir, RuntimeDb)> {
    legacy(|tx| {
        let mut unrelated = TurnRecord::new("agent-a", "turn-private-unrelated", 0);
        unrelated.waiting_condition_ids = vec!["private-content-must-not-be-adopted".into()];
        unrelated.terminal = Some(crate::types::TurnTerminalSummary {
            kind: crate::types::TurnTerminalKind::Completed,
            reason: None,
            no_brief_reason: None,
            completed_at: time(),
            duration_ms: 0,
        });
        upsert_turn_record_tx(tx, &unrelated)?;
        for index in 1..=512 {
            let mut filler = TurnRecord::new("agent-a", format!("filler-{index:04}"), index);
            filler.terminal = unrelated.terminal.clone();
            upsert_turn_record_tx(tx, &filler)?;
        }
        let mut input = message("replay-with-unrelated-hint");
        input.turn_id = Some(unrelated.turn_id.clone());
        append_message_tx(tx, &input)?;
        let mut replay = TurnRecord::new("agent-a", "turn-actual-replay", 513);
        replay.trigger = Some(crate::types::TurnTriggerSummary::from_message(&input));
        replay.input_message_ids = vec![input.id.clone()];
        replay.replay = canonical_replay.then_some(crate::types::TurnReplayProvenance {
            source_message_id: input.id,
            source_turn_id: unrelated.turn_id,
            reason: "interrupted_queue_claim_reentry".into(),
            prior_terminal: None,
        });
        upsert_turn_record_tx(tx, &replay)
    })
}

#[test]
fn canonical_replay_cannot_adopt_an_unqualified_existing_turn() -> Result<()> {
    let (_directory, db) = unrelated_replay_fixture(true)?;
    assert!(db
        .transaction(|tx| {
            prepare_input_evidence_snapshot_tx(
                tx,
                &scope(),
                &request(InputWindowSelector::GlobalTurns, 1),
            )
        })
        .is_err());
    Ok(())
}

#[test]
fn replay_hint_cannot_adopt_an_unrelated_turn_outside_the_fixed_window() -> Result<()> {
    let (_directory, db) = unrelated_replay_fixture(false)?;
    let adopted: i64 = db.connection()?.query_row(
        "SELECT COUNT(*) FROM input_evidence_eligibility WHERE family='turn' AND record_id='turn-private-unrelated'",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(adopted, 0);
    let captured = current(db.transaction(|tx| {
        prepare_input_evidence_snapshot_tx(
            tx,
            &scope(),
            &request(InputWindowSelector::GlobalTurns, 1),
        )
    })?)
    .resident
    .capture()?;
    assert_eq!(
        captured.message_turn_keys.get("replay-with-unrelated-hint"),
        Some(&Some("turn-actual-replay".into()))
    );
    assert!(captured
        .lookup(&Key::new(Family::Turn, "turn-private-unrelated"))
        .is_err());
    assert!(!captured.records.iter().any(|record| {
        matches!(&record.record, PreparedInputEvidence::Turn(turn)
            if turn.waiting_condition_ids.iter().any(|id| id == "private-content-must-not-be-adopted"))
    }));
    Ok(())
}

#[test]
fn queue_observer_revisions_do_not_invalidate_qualified_input_bodies() -> Result<()> {
    use crate::runtime_db::repositories::{try_claim_queued_message_tx, upsert_queue_entry_tx};
    use crate::types::{QueueEntryRecord, QueueEntryStatus};
    let queued = QueueEntryRecord {
        message_id: "queue-only-source".into(),
        agent_id: "agent-a".into(),
        priority: Priority::Normal,
        status: QueueEntryStatus::Queued,
        created_at: time(),
        updated_at: time(),
    };
    let (_directory, db) = legacy(|tx| {
        let actual = append_message_tx(tx, &message(&queued.message_id))?.0;
        let mut turn = TurnRecord::new("agent-a", "queue-only-turn", 1);
        turn.created_at = time();
        turn.input_message_ids.push(actual.id);
        turn.terminal = Some(crate::types::TurnTerminalSummary {
            kind: crate::types::TurnTerminalKind::Completed,
            reason: None,
            no_brief_reason: None,
            completed_at: time(),
            duration_ms: 0,
        });
        upsert_turn_record_tx(tx, &turn)?;
        upsert_queue_entry_tx(tx, &queued)?;
        Ok(())
    })?;
    let revisions = || -> Result<(i64, i64, i64)> {
        Ok(db.connection()?.query_row(
            "SELECT (SELECT revision FROM conversation_source_revisions WHERE source_kind='operator' AND source_id='queue-only-source'),summary_revision,detail_revision FROM conversation_turn_revisions WHERE agent_id='agent-a' AND turn_id='queue-only-turn'",
            [], |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?)),
        )?)
    };
    let before = revisions()?;
    // No input/evidence writer runs here: only the existing queue transition.
    db.transaction(|tx| {
        assert!(try_claim_queued_message_tx(tx, &queued)?);
        Ok(())
    })?;
    let after = revisions()?;
    assert!(after.0 > before.0 && after.1 > before.1 && after.2 > before.2);
    let mut policy = request(InputWindowSelector::GlobalTurns, 1);
    policy
        .mandatory_roots
        .insert(Key::new(Family::Message, &queued.message_id));
    let prepared =
        current(db.transaction(|tx| prepare_input_evidence_snapshot_tx(tx, &scope(), &policy))?);
    let captured = prepared.resident.capture()?;
    assert!(captured
        .records
        .iter()
        .any(|x| x.locator.key == Key::new(Family::Message, &queued.message_id)));
    assert_eq!(
        captured.message_turn_keys.get(&queued.message_id),
        Some(&Some("queue-only-turn".into()))
    );
    // Canonical assignment changes are reflected on read without quarantining.
    db.transaction(|tx| {
        tx.execute("UPDATE conversation_input_assignments SET turn_id='foreign-turn' WHERE agent_id='agent-a' AND message_id=?1", [&queued.message_id])?;
        let refreshed = current(load_input_evidence_snapshot_tx(tx, &scope(), &policy)?);
        assert_eq!(
            refreshed
                .resident
                .capture()?
                .message_turn_keys
                .get(&queued.message_id),
            Some(&None)
        );
        Ok(())
    })?;
    Ok(())
}

#[test]
fn upgraded_turn_and_message_use_canonical_body_and_owner() -> Result<()> {
    let (_directory, db) = legacy(|tx| {
        let mut turn = TurnRecord::new("agent-a", "unprepared-turn", 1);
        turn.created_at = time();
        turn.terminal = Some(crate::types::TurnTerminalSummary {
            kind: crate::types::TurnTerminalKind::Completed,
            reason: Some("before".into()),
            no_brief_reason: None,
            completed_at: time(),
            duration_ms: 0,
        });
        upsert_turn_record_tx(tx, &turn)?;
        let mut input = message("stale-hash-message");
        input.body = MessageBody::Text {
            text: "before".into(),
        };
        append_message_tx(tx, &input)?;
        Ok(())
    })?;
    let turn_key = Key::new(Family::Turn, "unprepared-turn");
    let msg_key = Key::new(Family::Message, "stale-hash-message");
    db.transaction(|tx| {
        let before = payload_on(tx, "agent-a", &turn_key)?.unwrap();
        let mut value: TurnRecord = serde_json::from_str(&before)?;
        value.terminal.as_mut().unwrap().reason = Some("after!".into());
        let after = serde_json::to_string(&value)?;
        tx.execute(
            "UPDATE turn_records SET payload_json=?1 WHERE agent_id='agent-a' AND turn_id=?2",
            params![after, turn_key.id],
        )?;
        let msg_before = payload_on(tx, "agent-a", &msg_key)?.unwrap();
        let msg_after = msg_before.replace("\"before\"", "\"after!\"");
        tx.execute(
            "UPDATE messages SET payload_json=?1 WHERE evidence_id=?2",
            params![msg_after, msg_key.id],
        )?;
        validate_existing_input_evidence_tx(tx, &scope(), &turn_key)?;
        validate_existing_input_evidence_tx(tx, &scope(), &msg_key)?;
        Ok(())
    })?;
    let turn_snapshot = current(db.transaction(|tx| {
        prepare_input_evidence_snapshot_tx(
            tx,
            &scope(),
            &request(InputWindowSelector::GlobalTurns, 1),
        )
    })?);
    assert!(turn_snapshot
        .resident
        .capture()?
        .lookup(&turn_key)?
        .is_some());
    let msg_snapshot = current(db.transaction(|tx| {
        prepare_input_evidence_snapshot_tx(
            tx,
            &scope(),
            &request(InputWindowSelector::TrustedOperator, 1),
        )
    })?);
    assert!(msg_snapshot.resident.capture()?.lookup(&msg_key)?.is_some());
    Ok(())
}

#[test]
fn nullable_hash_fixed_messages_validate_original_pretty_bytes_before_first_alias() -> Result<()> {
    use crate::runtime_db::repositories::upsert_queue_entry_tx;
    use crate::types::{QueueEntryRecord, QueueEntryStatus};
    let (_directory, db) = legacy(|tx| {
        for id in ["nullable-bad", "nullable-good"] {
            let mut input = message(id);
            input.body = MessageBody::Text {
                text: "before".into(),
            };
            let actual = append_message_tx(tx, &input)?.0;
            // Legitimate pre-upgrade raw formatting must be hashed as stored,
            // never replaced by reserializing a typed Message at capture time.
            let pretty = serde_json::to_string_pretty(&serde_json::to_value(&actual)?)?;
            tx.execute(
                "UPDATE messages SET content_hash=NULL,payload_json=?1 WHERE evidence_id=?2",
                params![pretty, id],
            )?;
            upsert_queue_entry_tx(
                tx,
                &QueueEntryRecord {
                    message_id: id.into(),
                    agent_id: "agent-a".into(),
                    priority: Priority::Normal,
                    status: QueueEntryStatus::Queued,
                    created_at: time(),
                    updated_at: time(),
                },
            )?;
        }
        let mut state = AgentState::new("agent-a");
        state.pending = 2;
        upsert_agent_state_tx(tx, &state)
    })?;
    let good = Key::new(Family::Message, "nullable-good");
    let bad = Key::new(Family::Message, "nullable-bad");
    let snapshot = current(db.transaction(|tx| {
        prepare_input_evidence_snapshot_tx(
            tx,
            &scope(),
            &request(InputWindowSelector::TrustedOperator, 1),
        )
    })?);
    let captured = snapshot.resident.capture()?;
    assert_eq!(captured.records.len(), 1);
    assert_eq!(captured.records[0].locator.key, good);
    let original_good = db
        .transaction(|tx| payload_on(tx, "agent-a", &good))?
        .unwrap();
    assert_eq!(
        captured.records[0].locator.content_digest,
        bytes_digest(original_good.as_bytes())
    );
    assert_eq!(
        db.transaction(|tx| canonical_input::revision_on(tx, &scope(), &bad))?,
        Some(1)
    );
    assert_eq!(
        db.transaction(|tx| payload_on(tx, "agent-a", &good))?
            .as_deref(),
        Some(original_good.as_str())
    );
    Ok(())
}

#[test]
fn asserted_missing_provider_source_is_focused_authority_evidence_not_lookup_absence() -> Result<()>
{
    use crate::runtime::resident_input_evidence::InputEvidenceReadError;

    let (_directory, db) = fresh()?;
    let (incoming, accepted) = db.transaction(|tx| {
        let incoming = append_message_tx(
            tx,
            &provider_lineage_recovery(
                "lineage-recovery-2",
                "lineage-recovery-1",
                "lineage-turn-1",
            ),
        )?
        .0;
        let accepted = register_committed_input_evidence_tx(
            tx,
            &scope(),
            &[CanonicalInputEvidence::Message(incoming.clone())],
        )?;
        Ok((incoming, accepted))
    })?;
    let wanted = provider_lineage_request(&incoming);
    let mut execution = crate::runtime::resident_input_evidence::ExecutionInputCoverage::default();
    execution.apply(&accepted.execution)?;
    let accepted = ResidentInputEvidence::bootstrap(
        scope(),
        accepted.records,
        InputEvidenceCoverage {
            selected_completion_brief_ids: Default::default(),
            completion_source_observations: Default::default(),
            recovery_source_absences: Default::default(),
            replay_source_absences: Default::default(),
            recovery_lineage_messages: Default::default(),
            execution,
            windows: Vec::new(),
            mandatory_roots: wanted.mandatory_roots.clone(),
            turn_transcript_keys: accepted.turn_transcript_keys,
            message_turn_keys: accepted.message_turn_keys,
            unavailable: BTreeSet::new(),
            record_limit: wanted.record_limit,
            byte_limit: wanted.byte_limit,
        },
    )?;
    // A normal Message writer qualified the body, not its asserted source IDs.
    // The owner preparation fast path must request one coherent observation.
    let error = accepted.capture_for_request(&wanted).unwrap_err();
    assert!(
        matches!(
            error.downcast_ref::<InputEvidenceReadError>(),
            Some(InputEvidenceReadError::NeedsPreparation(key)) if key == &Key::new(Family::Message, &incoming.id)
        ),
        "{error:#}"
    );
    let before =
        current(db.transaction(|tx| prepare_input_evidence_snapshot_tx(tx, &scope(), &wanted))?);
    let captured = before.resident.capture_for_request(&wanted)?;
    let proof = &captured.recovery_source_absences[&incoming.id];
    assert_eq!(
        proof.absent,
        BTreeSet::from([
            Key::new(Family::Message, "lineage-recovery-1"),
            Key::new(Family::Turn, "lineage-turn-1")
        ])
    );
    // This is dedicated authority evidence, never general-purpose None.
    assert!(captured
        .lookup(&Key::new(Family::Message, "lineage-recovery-1"))
        .is_err());
    let rejection = crate::runtime::provider_recovery::invalid_source_reason_from_captured(
        &captured, &incoming,
    )?;
    assert!(rejection.is_some());
    let old_error = crate::runtime::provider_recovery::resolve_from_captured(
        &captured,
        &incoming,
        &crate::domain::execution_protocol::ExecutionProtocolState::empty("agent-a"),
    )
    .unwrap_err();
    assert!(old_error
        .downcast_ref::<crate::runtime::resident_input_evidence::InputEvidenceReadError>()
        .is_none());
    assert!(old_error
        .downcast_ref::<InputEvidenceSnapshotError>()
        .is_none());

    // An accepted writer between planning and terminalization supplies the
    // real multihop sources. The newly captured view must replan, not drop on
    // the previous source_invalid reason. No consumer performs SQL fallback.
    let delta = db.transaction(|tx| {
        let actual = install_provider_lineage(tx)?;
        assert_eq!(actual, incoming);
        let records = [
            "lineage-original",
            "lineage-recovery-1",
            "lineage-recovery-2",
        ]
        .into_iter()
        .map(|id| {
            ContextDurableRead::new(tx, "agent-a")
                .message_by_id(id)?
                .context("fixture Message")
                .map(CanonicalInputEvidence::Message)
        })
        .collect::<Result<Vec<_>>>()?;
        register_committed_input_evidence_tx(tx, &scope(), &records)
    })?;
    // Any relevant source write invalidates the old absence proof. It cannot
    // survive as a stale authority rejection in the next resident generation.
    let updated = before
        .resident
        .with_committed(&delta, wanted.mandatory_roots.clone())?;
    if let Some(updated) = updated {
        assert!(updated.capture()?.recovery_source_absences.is_empty());
    }
    let fresh =
        current(db.transaction(|tx| prepare_input_evidence_snapshot_tx(tx, &scope(), &wanted))?);
    let fresh = fresh.resident.capture_for_request(&wanted)?;
    assert!(fresh.recovery_source_absences.is_empty());
    for id in ["lineage-attempt-0", "lineage-attempt-1"] {
        assert!(fresh.lookup(&Key::new(Family::Attempt, id))?.is_some());
    }
    assert!(
        crate::runtime::provider_recovery::invalid_source_reason_from_captured(&fresh, &incoming)?
            .is_none()
    );
    assert!(
        crate::runtime::provider_recovery::invalid_source_reason_from_captured(
            &captured, &incoming
        )?
        .is_some()
    );
    Ok(())
}

#[test]
fn asserted_existing_unqualified_or_pruned_provider_source_is_not_negative_authority() -> Result<()>
{
    for scenario in ["unqualified", "pruned", "foreign", "foreign_pruned"] {
        let (_directory, db) = fresh()?;
        let incoming = db.transaction(|tx| {
            let mut source = message("asserted-source");
            if scenario.starts_with("foreign") {
                source.agent_id = "foreign-agent".into();
            }
            let actual = append_message_tx(tx, &source)?.0;
            if scenario == "pruned" {
                register_committed_input_evidence_tx(
                    tx,
                    &scope(),
                    &[CanonicalInputEvidence::Message(actual)],
                )?;
                prune_input_evidence_for_test_tx(
                    tx,
                    &scope(),
                    &[Key::new(Family::Message, "asserted-source")],
                )?;
            } else if scenario == "foreign_pruned" {
                // A real foreign tombstone also prevents a never-existed proof.
                let mut foreign_identity = identity();
                foreign_identity.agent_id = "foreign-agent".into();
                upsert_agent_identity_tx(tx, &foreign_identity)?;
                let foreign_scope = InputEvidenceScope {
                    agent_id: "foreign-agent".into(),
                    identity_incarnation: 1,
                };
                register_committed_input_evidence_tx(
                    tx,
                    &foreign_scope,
                    &[CanonicalInputEvidence::Message(actual)],
                )?;
                prune_input_evidence_for_test_tx(
                    tx,
                    &foreign_scope,
                    &[Key::new(Family::Message, "asserted-source")],
                )?;
            }
            let incoming = append_message_tx(
                tx,
                &provider_lineage_recovery("asserted-recovery", "asserted-source", "missing-turn"),
            )?
            .0;
            register_committed_input_evidence_tx(
                tx,
                &scope(),
                &[CanonicalInputEvidence::Message(incoming.clone())],
            )?;
            Ok(incoming)
        })?;
        let result = db.transaction(|tx| {
            prepare_input_evidence_snapshot_tx(tx, &scope(), &provider_lineage_request(&incoming))
        });
        assert!(
            result.is_err(),
            "{scenario} must remain strict preparation debt"
        );
    }
    Ok(())
}

#[test]
fn history_selected_recovery_message_does_not_acquire_unrequested_authority_closure() -> Result<()>
{
    let (_directory, db) = fresh()?;
    db.transaction(|tx| {
        let old = append_message_tx(
            tx,
            &provider_lineage_recovery(
                "history-recovery",
                "unrequested-source",
                "unrequested-turn",
            ),
        )?
        .0;
        let mut turn = TurnRecord::new("agent-a", "history-hosting-turn", 1);
        turn.trigger = Some(crate::types::TurnTriggerSummary::from_message(&old));
        turn.input_message_ids = vec![old.id.clone()];
        upsert_turn_record_tx(tx, &turn)?;
        let turn = ContextDurableRead::new(tx, "agent-a")
            .turn_by_id(&turn.turn_id)?
            .context("history Turn")?;
        register_committed_input_evidence_tx(
            tx,
            &scope(),
            &[
                CanonicalInputEvidence::Message(old),
                CanonicalInputEvidence::Turn(turn),
            ],
        )
    })?;
    let captured = current(db.transaction(|tx| {
        prepare_input_evidence_snapshot_tx(
            tx,
            &scope(),
            &request(InputWindowSelector::GlobalTurns, 1),
        )
    })?)
    .resident
    .capture()?;
    assert!(captured
        .lookup(&Key::new(Family::Message, "history-recovery"))?
        .is_some());
    assert!(captured.recovery_source_absences.is_empty());
    for key in [
        Key::new(Family::Message, "unrequested-source"),
        Key::new(Family::Turn, "unrequested-turn"),
    ] {
        assert!(captured.lookup(&key).is_err());
        assert!(!captured
            .records
            .iter()
            .any(|record| record.locator.key == key));
    }
    Ok(())
}

#[test]
fn canonical_input_does_not_adopt_unowned_turn_after_upgrade() -> Result<()> {
    let mut turn_schema = String::new();
    let (_directory, db) = legacy(|_| Ok(()))?;
    db.transaction(|tx| {
        turn_schema = tx.query_row(
            "SELECT sql FROM sqlite_master WHERE type='table' AND name='turn_records'",
            [],
            |row| row.get(0),
        )?;
        tx.execute_batch("DROP TABLE turn_records")?;
        Ok(())
    })?;
    let policy = request(InputWindowSelector::GlobalTurns, 12);
    assert!(
        db.transaction(|tx| prepare_input_evidence_snapshot_tx(tx, &scope(), &policy))
            .is_err(),
        "ordinary preparation must not tolerate a missing canonical table"
    );
    db.transaction(|tx| {
        tx.execute_batch(&turn_schema)?;
        let turn = TurnRecord::new("agent-a", "post-cutover-turn", 1);
        upsert_turn_record_tx(tx, &turn)?;
        assert!(canonical_input::revision_on(
            tx,
            &scope(),
            &Key::new(Family::Turn, &turn.turn_id),
        )?
        .is_none());
        Ok(())
    })?;
    let loaded =
        current(db.transaction(|tx| prepare_input_evidence_snapshot_tx(tx, &scope(), &policy))?);
    assert!(loaded.resident.capture()?.records.is_empty());
    let mut explicit = policy;
    explicit
        .mandatory_roots
        .insert(Key::new(Family::Turn, "post-cutover-turn"));
    let error = db
        .transaction(|tx| prepare_input_evidence_snapshot_tx(tx, &scope(), &explicit))
        .unwrap_err();
    // A present canonical row outside the frozen seed is an unqualified
    // projection that requires explicit writer admission.
    assert!(
        matches!(error.downcast_ref::<InputEvidenceSnapshotError>(),
            Some(InputEvidenceSnapshotError::NeedsPreparation(id)) if id == "post-cutover-turn"),
        "{error:#}"
    );
    Ok(())
}

#[path = "input_evidence_work_cleanup_tests.rs"]
mod work_cleanup_tests;

#[test]
fn dispatch_briefs_read_fixed_members_without_alias_hydration_or_late_adoption() -> Result<()> {
    use crate::{runtime_db::evidence::insert_brief_evidence_tx, types::BriefKind};
    let mut fixed = BriefRecord::new("agent-a", BriefKind::Result, "fixed success", None, None);
    fixed.id = "fixed-dispatch-success".into();
    fixed.created_at = time();
    let (_directory, db) = legacy(|tx| insert_brief_evidence_tx(tx, &fixed))?;
    db.transaction(|tx| {
        let mut late = fixed.clone();
        late.id = "raw-late-dispatch-success".into();
        late.created_at += chrono::Duration::seconds(1);
        insert_brief_evidence_tx(tx, &late)?;
        let before: i64 =
            tx.query_row("SELECT COUNT(*) FROM input_evidence_current", [], |row| {
                row.get(0)
            })?;
        let briefs = qualified_dispatch_briefs_tx(tx, &scope(), 64, 1024 * 1024)?;
        assert_eq!(briefs, vec![fixed.clone()]);
        let after: i64 =
            tx.query_row("SELECT COUNT(*) FROM input_evidence_current", [], |row| {
                row.get(0)
            })?;
        assert_eq!(before, after);
        assert_eq!(
            qualified_dispatch_briefs_tx(tx, &scope(), 64, 1)?,
            vec![fixed.clone()]
        );
        Ok(())
    })?;
    Ok(())
}

#[test]
fn dispatch_briefs_follow_current_digest_and_pruning_and_never_successor_history() -> Result<()> {
    use crate::{runtime_db::evidence::insert_brief_evidence_tx, types::BriefKind};
    let (_directory, db) = fresh()?;
    let mut value = BriefRecord::new("agent-a", BriefKind::Result, "current success", None, None);
    value.id = "current-dispatch-success".into();
    value.created_at = time();
    db.transaction(|tx| {
        insert_brief_evidence_tx(tx, &value)?;
        register_committed_input_evidence_tx(
            tx,
            &scope(),
            &[CanonicalInputEvidence::Brief(value.clone())],
        )?;
        assert_eq!(
            qualified_dispatch_briefs_tx(tx, &scope(), 64, 1024 * 1024)?,
            vec![value.clone()]
        );
        let mut updated = value.clone();
        updated.text = "canonical update".into();
        tx.execute(
            "UPDATE briefs SET payload_json=?2 WHERE evidence_id=?1",
            params![value.id, serde_json::to_string(&updated)?],
        )?;
        assert_eq!(
            qualified_dispatch_briefs_tx(tx, &scope(), 64, 1024 * 1024)?,
            vec![updated]
        );
        tx.execute(
            "UPDATE briefs SET payload_json=?2 WHERE evidence_id=?1",
            params![value.id, serde_json::to_string(&value)?],
        )?;
        prune_input_evidence_for_test_tx(tx, &scope(), &[Key::new(Family::Brief, &value.id)])?;
        assert!(qualified_dispatch_briefs_tx(tx, &scope(), 64, 1024 * 1024)?.is_empty());
        let mut retained = value.clone();
        retained.id = "retained-prior-inc-success".into();
        insert_brief_evidence_tx(tx, &retained)?;
        register_committed_input_evidence_tx(
            tx,
            &scope(),
            &[CanonicalInputEvidence::Brief(retained)],
        )?;
        assert_eq!(
            qualified_dispatch_briefs_tx(tx, &scope(), 64, 1024 * 1024)?.len(),
            1
        );
        Ok(())
    })?;
    let mut successor = identity();
    successor.incarnation = 2;
    db.transaction(|tx| upsert_agent_identity_tx(tx, &successor))?;
    db.transaction(|tx| {
        let successor_scope = InputEvidenceScope {
            agent_id: "agent-a".into(),
            identity_incarnation: 2,
        };
        assert!(qualified_dispatch_briefs_tx(tx, &successor_scope, 64, 1024 * 1024)?.is_empty());
        assert!(qualified_dispatch_briefs_tx(tx, &scope(), 64, 1024 * 1024).is_err());
        Ok(())
    })?;
    Ok(())
}

fn legacy_linked_brief(tx: &Transaction<'_>, id: &str) -> Result<BriefRecord> {
    use crate::runtime_db::evidence::{append_audit_event_tx, insert_brief_evidence_tx};
    let mut brief = BriefRecord::new(
        "agent-a",
        crate::types::BriefKind::Result,
        "fixed result",
        None,
        None,
    );
    brief.id = id.into();
    brief.created_at = time();
    insert_brief_evidence_tx(tx, &brief)?;
    tx.execute("INSERT OR IGNORE INTO runtime_metadata(key,value,created_at,updated_at) VALUES('event_log_epoch','fixture-epoch',?1,?1)", [time().to_rfc3339()])?;
    let event = crate::types::brief_created_event_for(&brief)?;
    let (event, _) = append_audit_event_tx(tx, Some("agent-a"), &event)?;
    brief.created_event_seq = Some(event.event_seq);
    // Reproduce the historical migration: additive linkage, stale pre-link hash.
    tx.execute(
        "UPDATE briefs SET created_event_seq=?1,payload_json=?2 WHERE evidence_id=?3",
        params![
            i64::try_from(event.event_seq)?,
            serde_json::to_string(&brief)?,
            id
        ],
    )?;
    Ok(brief)
}

#[test]
fn fixed_brief_linkage_backfill_uses_exact_prelink_hash_without_repairing_history() -> Result<()> {
    let mut fixed = None;
    let (_directory, db) = legacy(|tx| {
        fixed = Some(legacy_linked_brief(tx, "fixed-linked")?);
        Ok(())
    })?;
    let fixed = fixed.unwrap();
    db.transaction(|tx| {
        let before: (String, String) = tx.query_row(
            "SELECT content_hash,payload_json FROM briefs WHERE evidence_id=?1",
            [&fixed.id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        assert_ne!(
            before.0,
            crate::runtime_db::evidence::content_hash(&before.1)
        );
        assert_eq!(
            qualified_dispatch_briefs_tx(tx, &scope(), 64, 1024 * 1024)?,
            vec![fixed.clone()]
        );
        let key = Key::new(Family::Brief, &fixed.id);
        validate_existing_input_evidence_tx(tx, &scope(), &key)?;
        let mut policy = request(InputWindowSelector::RecentBriefs, 64);
        policy.mandatory_roots.insert(key);
        let prepared = current(prepare_input_evidence_snapshot_tx(tx, &scope(), &policy)?);
        assert!(!prepared.resident.capture()?.records.is_empty());
        load_input_evidence_snapshot_tx(tx, &scope(), &policy)?;
        let after: (String, String) = tx.query_row(
            "SELECT content_hash,payload_json FROM briefs WHERE evidence_id=?1",
            [&fixed.id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        assert_eq!(before, after);
        Ok(())
    })
}

#[test]
fn brief_guard_and_dispatch_follow_canonical_ownership_after_upgrade() -> Result<()> {
    for change in ["body", "linkage", "event"] {
        let mut fixed = None;
        let (_directory, db) = legacy(|tx| {
            fixed = Some(legacy_linked_brief(tx, "fixed-linked")?);
            Ok(())
        })?;
        let mut fixed = fixed.unwrap();
        db.transaction(|tx| {
            match change {
                "body" => { fixed.text = "other result".into(); tx.execute("UPDATE briefs SET payload_json=?1 WHERE evidence_id=?2", params![serde_json::to_string(&fixed)?,fixed.id])?; }
                "linkage" => { fixed.created_event_seq = Some(fixed.created_event_seq.unwrap()+1); tx.execute("UPDATE briefs SET payload_json=?1,created_event_seq=?2 WHERE evidence_id=?3",params![serde_json::to_string(&fixed)?,i64::try_from(fixed.created_event_seq.unwrap())?,fixed.id])?; }
                _ => { tx.execute("DELETE FROM audit_events WHERE agent_id='agent-a' AND event_seq=?1", [i64::try_from(fixed.created_event_seq.unwrap())?])?; }
            }
            let key = Key::new(Family::Brief,&fixed.id);
            // Linkage or body edits do not change the durable owner.
            validate_existing_input_evidence_tx(tx,&scope(),&key)?;
            assert_eq!(qualified_dispatch_briefs_tx(tx,&scope(),64,1024*1024)?, vec![fixed.clone()]);
            Ok(())
        })?;
    }
    Ok(())
}

#[test]
fn aged_event_brief_dispatch_stays_deterministic_across_restart() -> Result<()> {
    let mut fixed = None;
    let (directory, db) = legacy(|tx| {
        fixed = Some(legacy_linked_brief(tx, "aged-linked")?);
        Ok(())
    })?;
    let fixed = fixed.unwrap();
    db.transaction(|tx| {
        // Retention-style aging removed the creating event; the persisted row
        // alone decides dispatch.
        tx.execute(
            "DELETE FROM audit_events WHERE agent_id='agent-a' AND event_seq=?1",
            [i64::try_from(fixed.created_event_seq.unwrap())?],
        )?;
        assert_eq!(
            qualified_dispatch_briefs_tx(tx, &scope(), 64, 1024 * 1024)?,
            vec![fixed.clone()]
        );
        Ok(())
    })?;
    drop(db);
    let db = RuntimeDb::open_and_migrate(
        directory.path().join("runtime.sqlite"),
        directory.path().join("runtime.lock"),
    )?;
    db.transaction(|tx| {
        assert_eq!(
            qualified_dispatch_briefs_tx(tx, &scope(), 64, 1024 * 1024)?,
            vec![fixed.clone()]
        );
        Ok(())
    })?;
    Ok(())
}

#[test]
fn fresh_or_late_brief_cannot_borrow_legacy_linkage_proof() -> Result<()> {
    for old in [false, true] {
        let (_directory, db) = if old { legacy(|_| Ok(()))? } else { fresh()? };
        db.transaction(|tx| {
            let brief = legacy_linked_brief(tx, "late-linked")?;
            assert!(register_committed_input_evidence_tx(
                tx,
                &scope(),
                &[CanonicalInputEvidence::Brief(brief)]
            )
            .is_err());
            Ok(())
        })?;
    }
    Ok(())
}

fn fixed_settled_source_fixture(queued_source: bool) -> Result<()> {
    use crate::domain::execution_protocol::{ConversationOutcome, ExecutionOutcome};
    let (_fresh_dir, fresh_db) = fresh()?;
    let mut attempt = claim_only_attempt(&fresh_db)?;
    attempt.state = ExecutionAttemptState::Settled;
    attempt.terminal_outcome_id = Some("fixed-settled-outcome".into());
    attempt.terminal_at = Some(time().to_rfc3339());
    let (_directory, db) = legacy(|tx| {
        let mut source = message("claim-source");
        source.turn_id = Some("claim-turn".into());
        let (source, _) = append_message_tx(tx, &source)?;
        assert_eq!(source.message_seq, Some(attempt.source.generation));
        let mut turn = TurnRecord::new("agent-a", "claim-turn", 1);
        turn.created_at = time();
        turn.input_message_ids.push(source.id.clone());
        turn.trigger = Some(crate::types::TurnTriggerSummary::from_message(&source));
        turn.terminal = Some(crate::types::TurnTerminalSummary {
            kind: crate::types::TurnTerminalKind::Completed,
            reason: None,
            no_brief_reason: None,
            completed_at: time(),
            duration_ms: 1,
        });
        if !queued_source {
            turn.idle_input_batch = Some(crate::types::IdleInputBatchRecord {
                anchor_message_id: source.id.clone(),
                activation_id: Some(attempt.attempt_id.clone()),
                sender_agent_id: "operator".into(),
                cutoff: time(),
                max_items: 1,
                max_bytes: 1024,
                rendered_bytes: 0,
                items: Vec::new(),
            });
        }
        upsert_turn_record_tx(tx, &turn)?;
        store_attempt(tx, &attempt)?;
        let outcome = ExecutionOutcomeRecord {
            outcome_id: attempt.terminal_outcome_id.clone().unwrap(),
            attempt_id: attempt.attempt_id.clone(),
            outcome: ExecutionOutcome::Conversation(ConversationOutcome::Replied),
            created_at: time().to_rfc3339(),
        };
        tx.execute("INSERT INTO execution_protocol_outcomes(agent_id,outcome_id,attempt_id,payload_json) VALUES(?1,?2,?3,?4)",params![attempt.agent_id,outcome.outcome_id,outcome.attempt_id,serde_json::to_string(&outcome)?])?;
        if queued_source {
            crate::runtime_db::repositories::upsert_queue_entry_tx(
                tx,
                &crate::types::QueueEntryRecord {
                    agent_id: "agent-a".into(),
                    message_id: source.id,
                    priority: Priority::Normal,
                    status: crate::types::QueueEntryStatus::Queued,
                    created_at: time(),
                    updated_at: time(),
                },
            )?;
        }
        Ok(())
    })?;
    let mut policy = request(InputWindowSelector::GlobalTurns, 1);
    if queued_source {
        policy.windows.clear();
        policy
            .mandatory_roots
            .insert(Key::new(Family::Message, "claim-source"));
    }
    let captured =
        current(db.transaction(|tx| prepare_input_evidence_snapshot_tx(tx, &scope(), &policy))?)
            .resident
            .capture()?;
    for (family, id) in [
        (Family::Attempt, attempt.attempt_id.as_str()),
        (Family::Outcome, "fixed-settled-outcome"),
    ] {
        assert!(captured
            .records
            .iter()
            .any(|r| r.locator.key == Key::new(family, id)));
    }
    db.transaction(|tx| {
        // Pointing at a nonexistent outcome fails closure resolution when that outcome row does not exist.
        tx.execute("UPDATE execution_protocol_attempts SET payload_json=replace(payload_json,'fixed-settled-outcome','other-settled-outcome') WHERE attempt_id=?1",[&attempt.attempt_id])?;
        assert!(load_input_evidence_snapshot_tx(tx,&scope(),&policy).is_err());
        Ok(())
    })
}

#[test]
fn fixed_mandatory_message_captures_its_settled_latest_attempt_and_outcome_bodies() -> Result<()> {
    fixed_settled_source_fixture(true)
}
#[test]
fn fixed_optional_turn_captures_its_idle_batch_activation_and_outcome() -> Result<()> {
    fixed_settled_source_fixture(false)
}

#[test]
fn fixed_metadata_selection_preserves_every_key_beyond_former_cumulative_quotas() -> Result<()> {
    let mut selected = BTreeSet::new();
    let mut bytes = MAX_METADATA_BYTES;
    extend_metadata_selection(
        &mut selected,
        &mut bytes,
        (0..=MAX_RECORDS).map(|index| Key::new(Family::Message, format!("source-{index}"))),
    )?;
    assert_eq!(selected.len(), MAX_RECORDS + 1);
    assert!(bytes > MAX_METADATA_BYTES);
    assert!(selected.contains(&Key::new(Family::Message, "source-0")));
    assert!(selected.contains(&Key::new(Family::Message, format!("source-{MAX_RECORDS}"))));
    Ok(())
}

#[test]
fn read_only_input_preparation_loads_fixed_members_without_writer_backfill() -> Result<()> {
    let (_directory, db) = legacy(|tx| {
        for id in ["fixed-one", "fixed-two", "outside-request"] {
            let mut entry = TranscriptEntry::new(
                "agent-a",
                TranscriptEntryKind::AssistantRound,
                Some(1),
                None,
                serde_json::json!({"blocks":[{"type":"text","text":id}]}),
            );
            entry.id = id.into();
            entry.created_at = time();
            append_transcript_entry_tx(tx, &entry)?;
        }
        Ok(())
    })?;
    let scope = scope();
    let mut wanted = request(InputWindowSelector::GlobalTurns, 1);
    wanted.windows.clear();
    wanted.mandatory_roots.extend(
        ["fixed-one", "fixed-two"]
            .into_iter()
            .map(|id| Key::new(Family::Transcript, id)),
    );
    let prepared = current(db.read_for_preparation(|tx| {
        let read = ContextDurableRead::new(tx, &scope.agent_id).scope_read()?;
        load_input_evidence_with_scope_read_tx(tx, &scope, wanted.borrowed(), false, read)
    })?);
    let captured = prepared.resident.capture_for_request(&wanted)?;
    for key in &wanted.mandatory_roots {
        assert!(captured.lookup(key)?.is_some());
    }
    db.transaction(|tx| {
        for key in &wanted.mandatory_roots {
            assert!(
                canonical_input::revision_on(tx, &scope, key)? == Some(1),
                "read-only preparation must not advance canonical revisions"
            );
        }
        assert_eq!(
            canonical_input::revision_on(
                tx,
                &scope,
                &Key::new(Family::Transcript, "outside-request")
            )?,
            Some(1)
        );
        Ok(())
    })?;
    Ok(())
}

/// Prompt admission reads the stored Outcome body through `decode_canonical`;
/// the retired WorkItem `needs_repair` encoding must converge there instead of
/// failing the whole admission.
#[test]
fn canonical_outcome_decode_converges_the_retired_needs_repair_encoding() -> Result<()> {
    let key = Key::new(Family::Outcome, "outcome:message:msg-1");
    let legacy = serde_json::json!({
        "outcome_id": "outcome:message:msg-1",
        "attempt_id": "attempt-1",
        "outcome": {
            "owner": "work_item",
            "outcome": {
                "kind": "needs_repair",
                "repair_id": "provider_dispatch_rejected:turn-1"
            }
        },
        "created_at": "2026-10-30T00:00:00Z"
    })
    .to_string();
    let CanonicalInputEvidence::Outcome(outcome) = decode_canonical(&key, &legacy, None)? else {
        panic!("expected the Outcome family record");
    };
    assert_eq!(
        outcome.outcome,
        crate::domain::execution_protocol::ExecutionOutcome::WorkItem(
            crate::domain::execution_protocol::WorkItemOutcome::Interrupted {
                reason: "provider_dispatch_rejected:turn-1".into()
            }
        )
    );
    // A damaged retired row still fails closed.
    let damaged = legacy.replace(",\"repair_id\":\"provider_dispatch_rejected:turn-1\"", "");
    assert!(decode_canonical(&key, &damaged, None).is_err());
    Ok(())
}

fn seed_schema_through(connection: &mut Connection, version: u32) -> Result<()> {
    ensure_migration_table(connection)?;
    for migration in MIGRATIONS
        .iter()
        .take_while(|migration| migration.version <= i64::from(version))
    {
        apply_migration(connection, migration)?;
    }
    Ok(())
}

/// Build `turn-000 -> msg-000 -> turn-001 -> ... -> turn-{depth}` with no
/// window selectors involved, so only the lineage traversal can reach the tail.
fn deep_turn_chain_tx(tx: &Transaction<'_>, depth: usize) -> Result<()> {
    // Create every owning Turn first so each message assignment below has a
    // persisted target; `upsert_turn_record_tx` validates that target.
    for index in 0..=depth {
        let mut turn =
            TurnRecord::new("agent-a", format!("turn-{index:03}"), u64::try_from(index)?);
        turn.created_at = time();
        upsert_turn_record_tx(tx, &turn)?;
    }
    // msg-{k} is assigned to turn-{k+1}. The only typed lineage path is then
    // turn-{k} -> msg-{k} -> turn-{k+1}, so the assignment must exist before
    // the message is attached to its turn below.
    for index in 0..depth {
        tx.execute(
            "INSERT INTO conversation_input_assignments(
               message_id,agent_id,turn_id,revision,assigned_at
             ) VALUES(?1,'agent-a',?2,1,?3)",
            params![
                format!("msg-{index:03}"),
                format!("turn-{:03}", index + 1),
                time().to_rfc3339()
            ],
        )?;
    }
    // Attaching an already-assigned message keeps that original target, so this
    // second pass only adds the Turn->Message edges without breaking the chain.
    for index in 0..=depth {
        let mut turn =
            TurnRecord::new("agent-a", format!("turn-{index:03}"), u64::try_from(index)?);
        turn.created_at = time();
        turn.input_message_ids = vec![format!("msg-{index:03}")];
        upsert_turn_record_tx(tx, &turn)?;
    }
    Ok(())
}

#[test]
fn metadata_closure_completes_deep_lineage_without_truncation() -> Result<()> {
    let mut connection = Connection::open_in_memory()?;
    seed_schema_through(&mut connection, 96)?;
    let tx = connection.transaction()?;
    // 40 alternating Turn->Message->Turn hops reach an edge depth of 80, well
    // past the retired 64-depth cap.
    deep_turn_chain_tx(&tx, 40)?;
    let roots = BTreeSet::from([Key::new(Family::Turn, "turn-000")]);

    let selected = metadata_closure(&tx, "agent-a", roots, None)?;
    for index in 0..=40 {
        assert!(
            selected.contains(&Key::new(Family::Turn, format!("turn-{index:03}"))),
            "missing turn-{index:03}"
        );
    }
    for index in 0..40 {
        assert!(
            selected.contains(&Key::new(Family::Message, format!("msg-{index:03}"))),
            "missing msg-{index:03}"
        );
    }
    Ok(())
}

#[test]
fn qualified_input_evidence_upgrade_finishes_over_deep_metadata_closure() -> Result<()> {
    let mut connection = Connection::open_in_memory()?;
    seed_schema_through(&mut connection, 95)?;
    {
        let tx = connection.transaction()?;
        // The chain lives below the 512-turn GlobalTurns window so the upgrade
        // must reach it through typed lineage instead of direct window roots.
        // 40 Turn->Message->Turn hops exceed the old 64-depth hard limit.
        deep_turn_chain_tx(&tx, 40)?;
        for index in 0..512u64 {
            let mut filler =
                TurnRecord::new("agent-a", format!("filler-{index:04}"), 10_000 + index);
            filler.created_at = time();
            upsert_turn_record_tx(&tx, &filler)?;
        }
        for index in 0..40 {
            append_message_tx(&tx, &message(&format!("msg-{index:03}")))?;
        }
        // Keep the single TrustedOperator window slot away from the chain.
        append_message_tx(&tx, &message("newest-operator"))?;
        tx.execute(
            "INSERT INTO episode_continuity_seeds(
               seed_id,agent_id,policy_version,boundary_id,identity_incarnation,
               source_kind,roots_json,candidate_payloads_json,import_required,captured_at
             ) VALUES(
               'seed-a','agent-a',1,'fixture',1,'upgrade_identity',?1,'[]',0,?2
             )",
            params![
                serde_json::json!({"record_digests": {"turn:turn-000": "fixture"}}).to_string(),
                time().to_rfc3339()
            ],
        )?;
        tx.commit()?;
    }

    let migration = MIGRATIONS
        .iter()
        .find(|migration| migration.version == 96)
        .context("missing qualified_input_evidence migration")?;
    apply_migration(&mut connection, migration)?;

    assert_eq!(
        connection.query_row(
            "SELECT name FROM schema_migrations WHERE version=96",
            [],
            |row| row.get::<_, String>(0)
        )?,
        "qualified_input_evidence"
    );
    let eligible = |family: &str, id: &str| -> Result<bool> {
        Ok(connection.query_row(
            "SELECT EXISTS(
               SELECT 1 FROM input_evidence_eligibility
               WHERE seed_id='seed-a' AND capture_phase='upgrade'
                 AND family=?1 AND record_id=?2
             )",
            params![family, id],
            |row| row.get(0),
        )?)
    };
    // The over-deep chain is fully qualified: no key is dropped for depth.
    for index in 0..=40 {
        assert!(
            eligible("turn", &format!("turn-{index:03}"))?,
            "turn-{index:03} missing from eligibility"
        );
    }
    for index in 0..40 {
        assert!(
            eligible("message", &format!("msg-{index:03}"))?,
            "msg-{index:03} missing from eligibility"
        );
    }
    Ok(())
}

fn legacy_interrupted_attempt(
    source: &MessageEnvelope,
    attempt_id: &str,
    turn_id: &str,
) -> crate::domain::execution_protocol::ExecutionAttempt {
    use crate::domain::execution_protocol::*;
    ExecutionAttempt {
        input_projection: None,
        attempt_id: attempt_id.into(),
        agent_id: source.agent_id.clone(),
        source_message_id: Some(source.id.clone()),
        source: ExecutionSource {
            identity: ExecutionSourceIdentity::QueueMessage {
                message_id: source.id.clone(),
            },
            generation: source.message_seq.unwrap(),
        },
        binding: ExecutionBinding::Conversation {
            interaction_id: source.id.clone(),
        },
        provenance: ExecutionProvenance {
            origin: ExecutionOrigin::Operator,
            trust: ExecutionTrust::OperatorInstruction,
            priority: ExecutionPriority::Normal,
            correlation_id: None,
            causation_id: None,
        },
        admitted_fences: AdmittedFences {
            source_revision: source.message_seq.unwrap(),
            work_item_source_revision: None,
            work_item_generation: None,
            rejoin: None,
            agent_control_revision: 1,
            host_registry_revision: 1,
        },
        state: ExecutionAttemptState::Interrupted,
        run_id: None,
        turn_id: Some(turn_id.into()),
        recovery_of_attempt_id: None,
        terminal_outcome_id: None,
        admitted_at: source.created_at.to_rfc3339(),
        terminal_at: None,
    }
}

fn insert_upgrade_seed(
    tx: &Transaction<'_>,
    seed: &str,
    agent: &str,
    message_id: &str,
) -> Result<()> {
    let mut digests = serde_json::Map::new();
    digests.insert(
        format!("message:{message_id}"),
        serde_json::json!("fixture"),
    );
    let roots_json = serde_json::json!({ "record_digests": digests }).to_string();
    tx.execute(
        "INSERT INTO episode_continuity_seeds(
           seed_id,agent_id,policy_version,boundary_id,identity_incarnation,
           source_kind,roots_json,candidate_payloads_json,import_required,captured_at
         ) VALUES(?1,?2,1,'fixture',1,'upgrade_identity',?3,'[]',0,?4)",
        params![seed, agent, roots_json, time().to_rfc3339()],
    )?;
    Ok(())
}

/// The #4694 incident shape: a v95 library where one agent's historical
/// Attempt references a Turn with no `turn_records` row and is not a closed
/// claim. The upgrade must finish, degrade that agent's seed behind an
/// auditable runtime_metadata record, and still capture every other agent's
/// seed normally (#4694 ruling option A).
#[test]
fn qualified_input_evidence_upgrade_degrades_unprovable_seed_and_finishes() -> Result<()> {
    let mut connection = Connection::open_in_memory()?;
    seed_schema_through(&mut connection, 95)?;
    {
        let tx = connection.transaction()?;
        // A provable seed for a second agent: episode seed uniqueness is
        // (agent_id, policy_version), so the healthy seed models another
        // agent on the same library whose upgrade must not be blocked.
        let (good, _) = append_message_tx(&tx, &message_for("agent-b", "msg-good"))?;
        let mut turn = TurnRecord::new("agent-b", "turn-good", 1);
        turn.created_at = time();
        upsert_turn_record_tx(&tx, &turn)?;
        let (hole, _) = append_message_tx(&tx, &message("msg-hole"))?;
        store_attempt(
            &tx,
            &legacy_interrupted_attempt(&good, "attempt-good", "turn-good"),
        )?;
        let hole_attempt = legacy_interrupted_attempt(&hole, "attempt-hole", "turn-hole");
        // S1: the unprovable failure carries the full attribution.
        let error = attempt_turn::observe(&tx, None, &hole_attempt, None).unwrap_err();
        let attributed = format!("{error:#}");
        for expected in ["agent-a", "attempt-hole", "turn-hole", "msg-hole"] {
            assert!(
                attributed.contains(expected),
                "{attributed} lacks {expected}"
            );
        }
        store_attempt(&tx, &hole_attempt)?;
        insert_upgrade_seed(&tx, "seed-good", "agent-b", "msg-good")?;
        insert_upgrade_seed(&tx, "seed-hole", "agent-a", "msg-hole")?;
        tx.commit()?;
    }

    let migration = MIGRATIONS
        .iter()
        .find(|migration| migration.version == 96)
        .context("missing qualified_input_evidence migration")?;
    apply_migration(&mut connection, migration)?;

    assert_eq!(
        connection.query_row(
            "SELECT name FROM schema_migrations WHERE version=96",
            [],
            |row| row.get::<_, String>(0)
        )?,
        "qualified_input_evidence"
    );
    let exists = |sql: &str, param: &str| -> Result<bool> {
        Ok(connection.query_row(sql, params![param], |row| row.get(0))?)
    };
    // The upgrade boundary is written even though one seed degraded.
    assert!(exists(
        "SELECT EXISTS(SELECT 1 FROM runtime_metadata WHERE key=?1)",
        "input_evidence/v1/fixed_upgrade"
    )?);
    // The degraded seed leaves no qualified conclusion behind.
    assert!(!exists(
        "SELECT EXISTS(
           SELECT 1 FROM input_evidence_captures
           WHERE seed_id=?1 AND capture_phase='upgrade'
         )",
        "seed-hole"
    )?);
    assert!(!exists(
        "SELECT EXISTS(
           SELECT 1 FROM input_evidence_eligibility
           WHERE seed_id=?1 AND capture_phase='upgrade'
         )",
        "seed-hole"
    )?);
    assert!(!exists(
        "SELECT EXISTS(
           SELECT 1 FROM input_evidence_seed_attempt_turns
           WHERE seed_id=?1 AND capture_phase='upgrade'
         )",
        "seed-hole"
    )?);
    // Every other seed is captured normally.
    assert!(exists(
        "SELECT EXISTS(
           SELECT 1 FROM input_evidence_captures
           WHERE seed_id=?1 AND capture_phase='upgrade'
         )",
        "seed-good"
    )?);
    assert!(exists(
        "SELECT EXISTS(
           SELECT 1 FROM input_evidence_eligibility
           WHERE seed_id=?1 AND capture_phase='upgrade'
             AND family='attempt' AND record_id='attempt-good'
         )",
        "seed-good"
    )?);
    assert!(exists(
        "SELECT EXISTS(
           SELECT 1 FROM input_evidence_seed_attempt_turns
           WHERE seed_id=?1 AND capture_phase='upgrade'
             AND attempt_id='attempt-good'
         )",
        "seed-good"
    )?);
    // The degradation record is queryable and carries the full attribution.
    let value: String = connection.query_row(
        "SELECT value FROM runtime_metadata WHERE key='input_evidence/v1/degraded_seed/seed-hole'",
        [],
        |row| row.get(0),
    )?;
    let record: serde_json::Value = serde_json::from_str(&value)?;
    assert_eq!(record["seed_id"], "seed-hole");
    assert_eq!(record["agent_id"], "agent-a");
    assert_eq!(record["attempt_id"], "attempt-hole");
    assert_eq!(record["turn_id"], "turn-hole");
    assert_eq!(record["source_message_id"], "msg-hole");
    assert_eq!(
        record["reason"],
        "Attempt lacks fixed claim-only Turn proof"
    );
    assert!(chrono::DateTime::parse_from_rfc3339(
        record["captured_at"].as_str().unwrap_or_default()
    )
    .is_ok());
    Ok(())
}

/// Integrity failures stay fatal: a corrupted canonical Turn payload aborts
/// the migration, leaves the schema at v95, and writes no degradation record.
#[test]
fn qualified_input_evidence_upgrade_still_aborts_on_turn_integrity_error() -> Result<()> {
    let mut connection = Connection::open_in_memory()?;
    seed_schema_through(&mut connection, 95)?;
    {
        let tx = connection.transaction()?;
        let (hole, _) = append_message_tx(&tx, &message("msg-hole"))?;
        let mut turn = TurnRecord::new("agent-a", "turn-hole", 1);
        turn.created_at = time();
        upsert_turn_record_tx(&tx, &turn)?;
        // The referenced Turn row exists but its payload is not a TurnRecord.
        tx.execute(
            "UPDATE turn_records SET payload_json='not-json' WHERE turn_id='turn-hole'",
            [],
        )?;
        store_attempt(
            &tx,
            &legacy_interrupted_attempt(&hole, "attempt-hole", "turn-hole"),
        )?;
        insert_upgrade_seed(&tx, "seed-hole", "agent-a", "msg-hole")?;
        tx.commit()?;
    }

    let migration = MIGRATIONS
        .iter()
        .find(|migration| migration.version == 96)
        .context("missing qualified_input_evidence migration")?;
    let error = apply_migration(&mut connection, migration).unwrap_err();
    let message = format!("{error:#}");
    assert!(
        message.contains("agent-a") && message.contains("seed-hole"),
        "{message}"
    );
    assert!(!connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM schema_migrations WHERE version=96)",
        [],
        |row| row.get::<_, bool>(0)
    )?);
    assert!(!connection.query_row(
        "SELECT EXISTS(
           SELECT 1 FROM runtime_metadata
           WHERE key='input_evidence/v1/degraded_seed/seed-hole'
         )",
        [],
        |row| row.get::<_, bool>(0)
    )?);
    Ok(())
}
