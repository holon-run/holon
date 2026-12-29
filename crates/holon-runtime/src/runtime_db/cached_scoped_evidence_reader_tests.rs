use std::collections::BTreeSet;
use std::sync::mpsc;

use anyhow::{Context, Result};
use chrono::{TimeZone, Utc};
use rusqlite::params;

use super::{CachedScopedEvidenceReader, ScopedEvidenceReadError, TranscriptHistoryMode};
use crate::context::inputs::ContextInputs;
use crate::runtime::resident_input_evidence::{
    InputEvidenceFamily as Family, InputEvidenceKey as Key, InputEvidenceScope, InputWindowSelector,
};
use crate::runtime::resident_task::{CapturedTasks, TaskCoverage, TaskHistoryCoverage};
use crate::runtime::resident_work::{CapturedWork, WorkHistoryCoverage};
use crate::runtime::versioned_domain::ScopeLiveness;
use crate::runtime_db::context_inputs::ContextDurableRead;
use crate::runtime_db::evidence::{
    append_message_tx, append_transcript_entry_tx, insert_brief_evidence_tx,
    insert_tool_evidence_tx, upsert_agent_identity_tx, upsert_agent_state_at_tx,
};
use crate::runtime_db::evidence_cache::DEFAULT_EVIDENCE_CACHE_BYTES;
use crate::runtime_db::input_evidence_snapshot::{
    load_input_evidence_with_scope_read_for_source_tx, prune_input_evidence_for_test_tx,
    register_committed_input_evidence_tx, CanonicalInputEvidence, InputEvidenceBootstrapSnapshot,
    InputEvidenceLoadRequest, InputPreparationSource, InputWindowRequest,
};
use crate::runtime_db::repositories::upsert_turn_record_tx;
use crate::runtime_db::turn_content_deletion::delete_turn_content;
use crate::runtime_db::{
    RuntimeDb, RuntimeDbReaderConfig, DEFAULT_ORDINARY_MAX_CONNECTIONS,
    DEFAULT_PREPARATION_MAX_CONNECTIONS,
};
use crate::types::{
    AgentIdentityRecord, AgentKind, AgentOwnership, AgentProfilePreset, AgentRegistryStatus,
    AgentState, AgentVisibility, AuthorityClass, BriefContentSource, BriefKind, BriefRecord,
    MessageBody, MessageEnvelope, MessageKind, MessageOrigin, Priority, ToolExecutionRecord,
    ToolExecutionStatus, TranscriptEntry, TranscriptEntryKind, TurnOwner, TurnRecord,
    TurnTerminalKind, TurnTerminalSummary,
};

fn fixture_time() -> chrono::DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 29, 8, 0, 0)
        .single()
        .expect("valid timestamp")
}

fn scope(agent_id: &str, incarnation: u64) -> InputEvidenceScope {
    InputEvidenceScope {
        agent_id: agent_id.to_owned(),
        identity_incarnation: incarnation,
    }
}

fn seed_agent_with_incarnation_tx(
    tx: &rusqlite::Transaction<'_>,
    agent_id: &str,
    incarnation: u64,
    status: AgentRegistryStatus,
) -> Result<()> {
    let mut identity = AgentIdentityRecord::new(
        agent_id,
        AgentKind::Named,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    identity.incarnation = incarnation;
    identity.status = status;
    identity.created_at = fixture_time();
    identity.updated_at = fixture_time();
    upsert_agent_identity_tx(tx, &identity)?;
    crate::runtime_db::episode_snapshot::ensure_fresh_episode_continuity_tx(
        tx,
        &identity,
        identity.updated_at,
    )?;
    let state = AgentState::new(agent_id);
    upsert_agent_state_at_tx(tx, &state, fixture_time())?;
    Ok(())
}

fn open_seeded_db(incarnation: u64) -> Result<(tempfile::TempDir, RuntimeDb)> {
    let dir = tempfile::tempdir()?;
    let db = RuntimeDb::open_and_migrate(
        dir.path().join("runtime.sqlite"),
        dir.path().join("runtime.lock"),
    )?;
    db.transaction(|tx| {
        seed_agent_with_incarnation_tx(tx, "agent-a", incarnation, AgentRegistryStatus::Active)
    })?;
    Ok((dir, db))
}

fn make_message(agent_id: &str, id: &str, seq_offset_s: i64, text: &str) -> MessageEnvelope {
    let mut value = MessageEnvelope::new(
        agent_id,
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: text.to_owned(),
        },
    );
    value.id = id.to_owned();
    value.created_at = fixture_time() + chrono::Duration::seconds(seq_offset_s);
    value
}

fn make_transcript(
    agent_id: &str,
    id: &str,
    turn_id: Option<&str>,
    kind: TranscriptEntryKind,
    related_message_id: Option<&str>,
    seq: u64,
    text: &str,
) -> TranscriptEntry {
    let data = match turn_id {
        Some(tid) => serde_json::json!({
            "turn_id": tid,
            "content": text,
        }),
        None => serde_json::json!({
            "content": text,
        }),
    };
    let mut entry = TranscriptEntry::new(
        agent_id,
        kind,
        None,
        related_message_id.map(str::to_owned),
        data,
    );
    entry.id = id.to_owned();
    entry.transcript_seq = Some(seq);
    entry.created_at = fixture_time() + chrono::Duration::milliseconds(seq as i64);
    entry
}

fn make_tool(
    agent_id: &str,
    id: &str,
    turn_id: Option<&str>,
    turn_index: u64,
    stdout_bytes: usize,
) -> ToolExecutionRecord {
    ToolExecutionRecord {
        id: id.to_owned(),
        agent_id: agent_id.to_owned(),
        work_item_id: None,
        turn_index,
        turn_id: turn_id.map(str::to_owned),
        tool_name: "ExecCommand".into(),
        created_at: fixture_time() + chrono::Duration::seconds(turn_index as i64),
        completed_at: Some(fixture_time() + chrono::Duration::seconds(turn_index as i64 + 1)),
        duration_ms: 15,
        authority_class: AuthorityClass::RuntimeInstruction,
        status: ToolExecutionStatus::Success,
        input: serde_json::json!({"cmd": "cargo test --lib"}),
        output: serde_json::json!({
            "result": {
                "exit_status": 0,
                "stdout_preview": "o".repeat(stdout_bytes),
            }
        }),
        summary: format!("completed {id}"),
        call_binding: None,
        invocation_surface: None,
    }
}

fn make_brief(
    agent_id: &str,
    id: &str,
    turn_id: &str,
    work_item_id: Option<&str>,
    kind: BriefKind,
    text: &str,
    transcript_entry_id: Option<&str>,
    offset_s: i64,
) -> BriefRecord {
    let mut brief = BriefRecord::new(agent_id, kind, text, None, None);
    brief.id = id.to_owned();
    brief.turn_id = Some(turn_id.to_owned());
    brief.work_item_id = work_item_id.map(str::to_owned);
    if let Some(entry_id) = transcript_entry_id {
        brief.content_source = BriefContentSource::TranscriptEntry {
            entry_id: entry_id.to_owned(),
            relation: Default::default(),
        };
    }
    brief.created_at = fixture_time() + chrono::Duration::seconds(offset_s);
    brief
}

fn empty_captured_work(sc: &InputEvidenceScope, revision: u64) -> CapturedWork {
    CapturedWork {
        scope: sc.clone(),
        revision,
        live_complete: true,
        live_work_ids: Default::default(),
        unresolved_wait_ids: Default::default(),
        active_frame_ids: Default::default(),
        turn_wait_keys: Default::default(),
        task_wait_keys: Default::default(),
        trigger_wait_keys: Default::default(),
        nonopen: WorkHistoryCoverage {
            limit: 0,
            keys: Vec::new(),
            is_exhaustive: true,
        },
        latest_results: Default::default(),
        observations: Default::default(),
        records: Vec::new(),
        budget: None,
    }
}

#[test]
fn stage2a_defaults_and_independent_reversion_work() -> Result<()> {
    assert_eq!(DEFAULT_EVIDENCE_CACHE_BYTES, 256 * 1024 * 1024);
    assert_eq!(DEFAULT_ORDINARY_MAX_CONNECTIONS, 16);
    assert_eq!(DEFAULT_PREPARATION_MAX_CONNECTIONS, 8);

    let dir = tempfile::tempdir()?;
    let mut db = RuntimeDb::open_and_migrate(
        dir.path().join("runtime.sqlite"),
        dir.path().join("runtime.lock"),
    )?;
    assert_eq!(db.ordinary_reader_capacity(), 16);
    assert_eq!(db.preparation_reader_capacity(), 8);
    if std::env::var_os("HOLON_EVIDENCE_CACHE_BYTES").is_none() {
        assert_eq!(db.evidence_cache().max_bytes(), 256 * 1024 * 1024);
    }

    // Independently revertible cache budget (128 MiB and 0 disabled).
    db.configure_evidence_cache_for_tests(128 * 1024 * 1024, 1024 * 1024);
    assert_eq!(db.evidence_cache().max_bytes(), 128 * 1024 * 1024);
    assert!(db.evidence_cache().is_enabled());
    db.configure_evidence_cache_for_tests(0, 1024 * 1024);
    assert_eq!(db.evidence_cache().max_bytes(), 0);
    assert!(!db.evidence_cache().is_enabled());

    // Independently revertible preparation pool limit (e.g., 4) without code/DDL changes.
    let dir_reverted = tempfile::tempdir()?;
    let reverted_db = RuntimeDb::open_and_migrate_with_reader_config(
        dir_reverted.path().join("runtime.sqlite"),
        dir_reverted.path().join("runtime.lock"),
        RuntimeDbReaderConfig::new(16, 4)?,
    )?;
    assert_eq!(reverted_db.ordinary_reader_capacity(), 16);
    assert_eq!(reverted_db.preparation_reader_capacity(), 4);
    Ok(())
}

#[test]
fn stage2a_cold_warm_disabled_and_eviction_parity_with_resident_context_inputs() -> Result<()> {
    let (_dir, mut db) = open_seeded_db(1)?;
    let sc = scope("agent-a", 1);

    db.transaction(|tx| {
        let (m1, _) = append_message_tx(tx, &make_message("agent-a", "msg-1", 1, "operator one"))?;
        let (m2, _) = append_message_tx(tx, &make_message("agent-a", "msg-2", 2, "operator two"))?;
        let tool1 = make_tool("agent-a", "tool-1", Some("turn-1"), 1, 64 * 1024);
        insert_tool_evidence_tx(tx, &tool1)?;
        let tool2 = make_tool("agent-a", "tool-2", Some("turn-2"), 2, 16 * 1024);
        insert_tool_evidence_tx(tx, &tool2)?;
        let (tr_in, _) = append_transcript_entry_tx(
            tx,
            &make_transcript(
                "agent-a",
                "tr-1-in",
                Some("turn-1"),
                TranscriptEntryKind::IncomingMessage,
                Some("msg-1"),
                1,
                "incoming prompt",
            ),
        )?;
        let (tr_asst, _) = append_transcript_entry_tx(
            tx,
            &make_transcript(
                "agent-a",
                "tr-1-asst",
                Some("turn-1"),
                TranscriptEntryKind::AssistantRound,
                None,
                2,
                "assistant reply",
            ),
        )?;
        let (tr_tools, _) = append_transcript_entry_tx(
            tx,
            &make_transcript(
                "agent-a",
                "tr-2-tools",
                Some("turn-2"),
                TranscriptEntryKind::ToolResults,
                None,
                3,
                "tool results",
            ),
        )?;
        let brief1 = make_brief(
            "agent-a",
            "brief-1",
            "turn-1",
            Some("work-1"),
            BriefKind::Result,
            "turn 1 summary",
            Some("tr-1-in"),
            1,
        );
        insert_brief_evidence_tx(tx, &brief1)?;
        let brief2 = make_brief(
            "agent-a",
            "brief-2",
            "turn-2",
            None,
            BriefKind::Ack,
            "turn 2 ack",
            None,
            2,
        );
        insert_brief_evidence_tx(tx, &brief2)?;

        let owner = TurnOwner::AgentLifecycle {
            agent_id: "agent-a".into(),
        };
        let mut turn1 = TurnRecord::new("agent-a", "turn-1", 1);
        turn1.owner = Some(owner.clone());
        turn1.input_message_ids = vec!["msg-1".into()];
        turn1.tool_execution_ids = vec!["tool-1".into()];
        turn1.produced_brief_ids = vec!["brief-1".into()];
        turn1.terminal = Some(TurnTerminalSummary {
            kind: TurnTerminalKind::Completed,
            completed_at: fixture_time() + chrono::Duration::seconds(1),
            reason: None,
            no_brief_reason: None,
            duration_ms: 10,
        });
        upsert_turn_record_tx(tx, &turn1)?;

        let mut turn2 = TurnRecord::new("agent-a", "turn-2", 2);
        turn2.owner = Some(owner.clone());
        turn2.input_message_ids = vec!["msg-2".into()];
        turn2.tool_execution_ids = vec!["tool-2".into()];
        turn2.produced_brief_ids = vec!["brief-2".into()];
        turn2.terminal = Some(TurnTerminalSummary {
            kind: TurnTerminalKind::Completed,
            completed_at: fixture_time() + chrono::Duration::seconds(2),
            reason: None,
            no_brief_reason: None,
            duration_ms: 12,
        });
        upsert_turn_record_tx(tx, &turn2)?;

        // Turn 3 intentionally has zero transcript entries to verify empty-turn batch handling.
        let mut turn3 = TurnRecord::new("agent-a", "turn-3-empty", 3);
        turn3.owner = Some(owner);
        turn3.terminal = Some(TurnTerminalSummary {
            kind: TurnTerminalKind::Completed,
            completed_at: fixture_time() + chrono::Duration::seconds(3),
            reason: None,
            no_brief_reason: None,
            duration_ms: 5,
        });
        upsert_turn_record_tx(tx, &turn3)?;

        tx.execute(
            "INSERT OR IGNORE INTO conversation_input_assignments(message_id, agent_id, turn_id, revision, assigned_at)
             VALUES ('msg-1', 'agent-a', 'turn-1', 1, ?1), ('msg-2', 'agent-a', 'turn-2', 1, ?1)",
            params![holon_storage::codec::timestamp(fixture_time())],
        )?;

        let durable = ContextDurableRead::new(tx, "agent-a");
        let stored_t1 = durable.turn_by_id("turn-1")?.context("turn-1")?;
        let stored_t2 = durable.turn_by_id("turn-2")?.context("turn-2")?;
        let stored_t3 = durable
            .turn_by_id("turn-3-empty")?
            .context("turn-3-empty")?;
        register_committed_input_evidence_tx(
            tx,
            &sc,
            &[
                CanonicalInputEvidence::Message(m1),
                CanonicalInputEvidence::Message(m2),
                CanonicalInputEvidence::ToolExecution(tool1),
                CanonicalInputEvidence::ToolExecution(tool2),
                CanonicalInputEvidence::Transcript(tr_in),
                CanonicalInputEvidence::Transcript(tr_asst),
                CanonicalInputEvidence::Transcript(tr_tools),
                CanonicalInputEvidence::Brief(brief1),
                CanonicalInputEvidence::Brief(brief2),
                CanonicalInputEvidence::Turn(stored_t1),
                CanonicalInputEvidence::Turn(stored_t2),
                CanonicalInputEvidence::Turn(stored_t3),
            ],
        )?;
        Ok(())
    })?;

    // Uncommitted writer transactions (`PRAGMA query_only = 0`) must never populate cache.
    db.transaction(|tx| {
        let scope_read = ContextDurableRead::new(tx, "agent-a").scope_read()?;
        let reader = CachedScopedEvidenceReader::new(
            tx,
            sc.clone(),
            &scope_read,
            ScopeLiveness::ActiveOnly,
            Some(1),
        )?;
        assert_eq!(reader.turns(4)?.len(), 3);
        Ok(())
    })?;
    assert_eq!(
        db.evidence_cache().stats().resident_entries,
        0,
        "writer transaction must bypass VersionedEvidenceCache"
    );

    // Reference baseline from ResidentContextInputs.
    let owner = TurnOwner::AgentLifecycle {
        agent_id: "agent-a".into(),
    };
    let load_request = InputEvidenceLoadRequest {
        query: None,
        selected_completion_brief_ids: Default::default(),
        interrupted_sources: Default::default(),
        windows: vec![
            InputWindowRequest {
                selector: InputWindowSelector::GlobalTurns,
                limit: 8,
            },
            InputWindowRequest {
                selector: InputWindowSelector::OwnerTurns {
                    owner: owner.clone(),
                },
                limit: 8,
            },
            InputWindowRequest {
                selector: InputWindowSelector::RecentBriefs,
                limit: 8,
            },
            InputWindowRequest {
                selector: InputWindowSelector::RecentTools,
                limit: 8,
            },
            InputWindowRequest {
                selector: InputWindowSelector::RecentTranscript,
                limit: 8,
            },
            InputWindowRequest {
                selector: InputWindowSelector::TrustedOperator,
                limit: 1,
            },
        ],
        mandatory_roots: BTreeSet::from([
            Key::new(Family::Message, "msg-1"),
            Key::new(Family::Message, "msg-2"),
        ]),
        record_limit: 512,
        byte_limit: 8 * 1024 * 1024,
    };
    let captured = db.read_for_preparation(|tx| {
        let read = ContextDurableRead::new(tx, "agent-a").scope_read()?;
        let snapshot = load_input_evidence_with_scope_read_for_source_tx(
            tx,
            &sc,
            load_request.borrowed(),
            ScopeLiveness::ActiveOnly,
            read,
            Some(InputPreparationSource::OwnerChange),
        )?;
        let InputEvidenceBootstrapSnapshot::Current(curr) = snapshot else {
            anyhow::bail!("expected current snapshot");
        };
        curr.resident.capture()
    })?;
    let work = empty_captured_work(&sc, 0);
    let state = AgentState::new("agent-a");
    let resident_inputs =
        crate::context::inputs::ResidentContextInputs::new(&captured, &work, &state, &[])?;

    let expected_anchor = resident_inputs.anchor_messages()?;
    let expected_turns = resident_inputs.turns(3)?;
    let expected_owner_turns = resident_inputs.turns_for_owner(&owner, 3)?;
    let expected_history_turns: Vec<TurnRecord> = resident_inputs
        .history_turns(Some(&owner), "msg-current", 2)?
        .into_iter()
        .map(|t| (*t).clone())
        .collect();
    let expected_tools = resident_inputs.tools(2)?;
    let expected_briefs = resident_inputs.briefs(2)?;
    let expected_loaded_hist_tr: Vec<TranscriptEntry> = resident_inputs
        .history_transcript(8)?
        .into_iter()
        .map(|e| (*e).clone())
        .collect();
    let turn_ids = vec![
        "turn-1".to_owned(),
        "turn-2".to_owned(),
        "turn-3-empty".to_owned(),
    ];
    let expected_turn_hist_tr: Vec<TranscriptEntry> = resident_inputs
        .history_transcript_for_turns(&turn_ids)?
        .into_iter()
        .map(|e| (*e).clone())
        .collect();
    let expected_assignments = resident_inputs
        .history_message_assignments(BTreeSet::from(["msg-1".to_owned(), "msg-2".to_owned()]))?;
    let expected_brief_text = resident_inputs
        .history_brief_text(&expected_briefs[0])?
        .as_str()
        .to_owned();

    let verify_pass = |db: &RuntimeDb| -> Result<()> {
        db.read_for_preparation(|tx| {
            let scope_read = ContextDurableRead::new(tx, "agent-a").scope_read()?;
            let reader = CachedScopedEvidenceReader::new(
                tx,
                sc.clone(),
                &scope_read,
                ScopeLiveness::ActiveOnly,
                Some(1),
            )?;
            assert_eq!(reader.anchor_messages()?, expected_anchor);
            assert_eq!(reader.turns(3)?, expected_turns);
            assert_eq!(reader.turns_for_owner(&owner, 3)?, expected_owner_turns);
            let actual_hist_turns: Vec<TurnRecord> =
                ContextInputs::history_turns(&reader, Some(&owner), "msg-current", 2)?
                    .into_iter()
                    .map(|t| (*t).clone())
                    .collect();
            assert_eq!(actual_hist_turns, expected_history_turns);
            assert_eq!(reader.tools(2)?, expected_tools);
            assert_eq!(reader.briefs(2)?, expected_briefs);
            let actual_loaded_tr: Vec<TranscriptEntry> =
                ContextInputs::history_transcript(&reader, 8)?
                    .into_iter()
                    .map(|e| (*e).clone())
                    .collect();
            assert_eq!(actual_loaded_tr, expected_loaded_hist_tr);
            let actual_turn_tr: Vec<TranscriptEntry> =
                ContextInputs::history_transcript_for_turns(&reader, &turn_ids)?
                    .into_iter()
                    .map(|e| (*e).clone())
                    .collect();
            assert_eq!(actual_turn_tr, expected_turn_hist_tr);
            assert_eq!(
                ContextInputs::history_message_assignments(
                    &reader,
                    BTreeSet::from(["msg-1".to_owned(), "msg-2".to_owned()])
                )?,
                expected_assignments
            );
            assert_eq!(reader.assigned_turn_for_message("msg-missing")?, None);
            assert_eq!(
                ContextInputs::history_brief_text(&reader, &expected_briefs[0])?.as_str(),
                expected_brief_text
            );
            let completion = reader
                .latest_completion_brief_for_work_item("work-1")?
                .context("expected completion brief for work-1")?;
            assert_eq!(completion.brief.id, "brief-1");
            assert_eq!(
                completion.content_source.as_ref().map(|e| e.id.as_str()),
                Some("tr-1-in")
            );
            assert_eq!(
                completion.source_message.as_ref().map(|m| m.id.as_str()),
                Some("msg-1")
            );

            // Cold mode returns all transcript kinds including IncomingMessage.
            let cold_reader = CachedScopedEvidenceReader::new(
                tx,
                sc.clone(),
                &scope_read,
                ScopeLiveness::ActiveOnly,
                Some(1),
            )?
            .with_transcript_history_mode(TranscriptHistoryMode::FullColdWindow);
            assert_eq!(ContextInputs::history_transcript(&cold_reader, 8)?.len(), 3);
            Ok(())
        })
    };

    // 1. Cold cache pass -> populates VersionedEvidenceCache.
    db.evidence_cache().clear_all();
    verify_pass(&db)?;
    let after_cold = db.evidence_cache().stats();
    assert!(
        after_cold.puts >= 10,
        "expected cold pass to populate cache: {after_cold:?}"
    );

    // 2. Warm cache pass -> 0 misses, 100% cache hits!
    verify_pass(&db)?;
    let after_warm = db.evidence_cache().stats();
    assert_eq!(
        after_warm.misses, after_cold.misses,
        "warm pass must not incur any cache misses"
    );
    assert!(after_warm.hits > after_cold.hits);

    // 3. Ordinary reader pool (`with_read`) also shares VersionedEvidenceCache cleanly.
    let hits_before_ordinary = db.evidence_cache().stats().hits;
    db.with_read(|conn| {
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Deferred)?;
        let scope_read = ContextDurableRead::new(&tx, "agent-a").scope_read()?;
        let reader = CachedScopedEvidenceReader::new(
            &tx,
            sc.clone(),
            &scope_read,
            ScopeLiveness::ActiveOnly,
            Some(1),
        )?;
        assert_eq!(reader.turns(3)?, expected_turns);
        tx.commit()?;
        Ok(())
    })?;
    assert!(db.evidence_cache().stats().hits >= hits_before_ordinary + 3);

    // 4. Disabled cache (`0` bytes) parity.
    db.configure_evidence_cache_for_tests(0, 0);
    verify_pass(&db)?;

    // 5. Forced tight LRU eviction parity (64 KiB total -> 1 KiB per shard).
    db.configure_evidence_cache_for_tests(64 * 1024, 64 * 1024);
    verify_pass(&db)?;
    verify_pass(&db)?;
    Ok(())
}

#[test]
fn stage2a_enforces_incarnation_scope_tombstones_and_rejects_foreign_incarnation() -> Result<()> {
    let (_dir, db) = open_seeded_db(1)?;
    let sc_v1 = scope("agent-a", 1);
    let sc_v2 = scope("agent-a", 2);

    // Seed incarnation 1 records and warm them into VersionedEvidenceCache.
    db.transaction(|tx| {
        let (m_v1, _) =
            append_message_tx(tx, &make_message("agent-a", "msg-v1", 1, "inc1 prompt"))?;
        let mut t_v1 = TurnRecord::new("agent-a", "turn-v1", 1);
        t_v1.input_message_ids = vec!["msg-v1".into()];
        upsert_turn_record_tx(tx, &t_v1)?;
        let stored_t_v1 = ContextDurableRead::new(tx, "agent-a")
            .turn_by_id("turn-v1")?
            .context("turn-v1")?;
        register_committed_input_evidence_tx(
            tx,
            &sc_v1,
            &[
                CanonicalInputEvidence::Message(m_v1),
                CanonicalInputEvidence::Turn(stored_t_v1),
            ],
        )?;
        Ok(())
    })?;
    db.read_for_preparation(|tx| {
        let scope_read = ContextDurableRead::new(tx, "agent-a").scope_read()?;
        let reader = CachedScopedEvidenceReader::new(
            tx,
            sc_v1.clone(),
            &scope_read,
            ScopeLiveness::ActiveOnly,
            None,
        )?;
        assert_eq!(reader.turns(4)?.len(), 1);
        assert!(reader.message_by_id("msg-v1")?.is_some());
        Ok(())
    })?;
    assert!(
        db.evidence_cache()
            .contains_any_for_record("agent-a", Family::Turn, "turn-v1"),
        "incarnation-1 Turn should be warm in cache"
    );

    // Advance agent-a to incarnation 2 (without wiping inc-1 rows, simulating residual/foreign-inc rows)
    // and insert one NULL-incarnation/revision historical row + two valid incarnation-2 rows.
    db.transaction(|tx| {
        seed_agent_with_incarnation_tx(tx, "agent-a", 2, AgentRegistryStatus::Active)?;
        let _ = append_message_tx(tx, &make_message("agent-a", "msg-null", 2, "legacy null"))?;
        let (m_v2_keep, _) =
            append_message_tx(tx, &make_message("agent-a", "msg-v2-keep", 3, "inc2 keep"))?;
        let (m_v2_prune, _) = append_message_tx(
            tx,
            &make_message("agent-a", "msg-v2-prune", 4, "inc2 prune"),
        )?;
        let mut t_v2 = TurnRecord::new("agent-a", "turn-v2", 2);
        t_v2.input_message_ids = vec!["msg-v2-keep".into()];
        upsert_turn_record_tx(tx, &t_v2)?;
        let stored_t_v2 = ContextDurableRead::new(tx, "agent-a")
            .turn_by_id("turn-v2")?
            .context("turn-v2")?;
        register_committed_input_evidence_tx(
            tx,
            &sc_v2,
            &[
                CanonicalInputEvidence::Message(m_v2_keep),
                CanonicalInputEvidence::Message(m_v2_prune),
                CanonicalInputEvidence::Turn(stored_t_v2),
            ],
        )?;
        Ok(())
    })?;

    // Warm incarnation-2 records in cache.
    db.read_for_preparation(|tx| {
        let scope_read = ContextDurableRead::new(tx, "agent-a").scope_read()?;
        // Legacy ContextDurableRead without incarnation scoping leaks turn-v1:
        assert_eq!(ContextDurableRead::new(tx, "agent-a").turns(10)?.len(), 2);

        // CachedScopedEvidenceReader strictly enforces incarnation 2:
        let reader = CachedScopedEvidenceReader::new(
            tx,
            sc_v2.clone(),
            &scope_read,
            ScopeLiveness::ActiveOnly,
            None,
        )?;
        let turns = reader.turns(10)?;
        assert_eq!(turns.len(), 1);
        assert_eq!(turns[0].turn_id, "turn-v2");
        assert_eq!(reader.anchor_messages()?[0].id, "msg-v2-prune");
        assert!(reader.message_by_id("msg-v2-prune")?.is_some());

        // Point lookups on incarnation-1 or NULL-revision rows surface typed UnqualifiedRecord errors!
        for bad_msg in ["msg-v1", "msg-null"] {
            let err = reader.message_by_id(bad_msg).unwrap_err();
            assert!(
                matches!(
                    err.downcast_ref::<ScopedEvidenceReadError>(),
                    Some(ScopedEvidenceReadError::UnqualifiedRecord { .. })
                ),
                "expected UnqualifiedRecord for {bad_msg}, got {err:#}"
            );
        }
        let turn_err = reader.turn_by_id("turn-v1").unwrap_err();
        assert!(matches!(
            turn_err.downcast_ref::<ScopedEvidenceReadError>(),
            Some(ScopedEvidenceReadError::UnqualifiedRecord { .. })
        ));
        Ok(())
    })?;

    // Prune `msg-v2-prune` WITHOUT calling cache eviction first: Step 1 tombstone
    // verification on `tx` must still exclude it even while its body sits in RAM!
    db.transaction(|tx| {
        let _ = prune_input_evidence_for_test_tx(
            tx,
            &sc_v2,
            &[Key::new(Family::Message, "msg-v2-prune")],
        )?;
        Ok(())
    })?;
    assert!(db.evidence_cache().contains_any_for_record(
        "agent-a",
        Family::Message,
        "msg-v2-prune"
    ));
    db.read_for_preparation(|tx| {
        let scope_read = ContextDurableRead::new(tx, "agent-a").scope_read()?;
        let reader = CachedScopedEvidenceReader::new(
            tx,
            sc_v2.clone(),
            &scope_read,
            ScopeLiveness::ActiveOnly,
            None,
        )?;
        assert!(reader.message_by_id("msg-v2-prune")?.is_none());
        assert!(reader.is_tombstoned(&Key::new(Family::Message, "msg-v2-prune"))?);
        assert_eq!(reader.anchor_messages()?[0].id, "msg-v2-keep");
        Ok(())
    })?;
    Ok(())
}

#[test]
fn stage2a_live_message_assignment_and_turn_redaction_invalidation() -> Result<()> {
    let (_dir, db) = open_seeded_db(1)?;
    let sc = scope("agent-a", 1);

    db.transaction(|tx| {
        let (m1, _) = append_message_tx(tx, &make_message("agent-a", "msg-1", 1, "secret input"))?;
        let (m_late, _) =
            append_message_tx(tx, &make_message("agent-a", "msg-late", 2, "later input"))?;
        let (tr1, _) = append_transcript_entry_tx(
            tx,
            &make_transcript(
                "agent-a",
                "tr-1",
                Some("turn-1"),
                TranscriptEntryKind::AssistantRound,
                None,
                1,
                "secret assistant output",
            ),
        )?;
        let mut t1 = TurnRecord::new("agent-a", "turn-1", 1);
        t1.input_message_ids = vec!["msg-1".into()];
        t1.terminal = Some(TurnTerminalSummary {
            kind: TurnTerminalKind::Completed,
            completed_at: fixture_time() + chrono::Duration::seconds(1),
            reason: Some("sensitive secret reason".into()),
            no_brief_reason: None,
            duration_ms: 5,
        });
        upsert_turn_record_tx(tx, &t1)?;
        tx.execute(
            "INSERT OR IGNORE INTO conversation_input_assignments(message_id, agent_id, turn_id, revision, assigned_at)
             VALUES ('msg-1', 'agent-a', 'turn-1', 1, ?1)",
            params![holon_storage::codec::timestamp(fixture_time())],
        )?;
        let stored_t1 = ContextDurableRead::new(tx, "agent-a")
            .turn_by_id("turn-1")?
            .context("turn-1")?;
        register_committed_input_evidence_tx(
            tx,
            &sc,
            &[
                CanonicalInputEvidence::Message(m1),
                CanonicalInputEvidence::Message(m_late),
                CanonicalInputEvidence::Transcript(tr1),
                CanonicalInputEvidence::Turn(stored_t1),
            ],
        )?;
        Ok(())
    })?;

    // Warm `msg-late` and `turn-1` into VersionedEvidenceCache.
    db.read_for_preparation(|tx| {
        let scope_read = ContextDurableRead::new(tx, "agent-a").scope_read()?;
        let reader = CachedScopedEvidenceReader::new(
            tx,
            sc.clone(),
            &scope_read,
            ScopeLiveness::ActiveOnly,
            None,
        )?;
        assert_eq!(reader.assigned_turn_for_message("msg-late")?, None);
        assert_eq!(
            reader
                .turn_by_id("turn-1")?
                .context("turn-1")?
                .terminal
                .as_ref()
                .and_then(|t| t.reason.as_deref()),
            Some("sensitive secret reason")
        );
        Ok(())
    })?;

    // Assign `msg-late` to an unborn turn -> assignment remains None until Turn is born in scope.
    db.transaction(|tx| {
        tx.execute(
            "INSERT INTO conversation_input_assignments(message_id, agent_id, turn_id, revision, assigned_at)
             VALUES ('msg-late', 'agent-a', 'turn-2', 1, ?1)",
            params![holon_storage::codec::timestamp(fixture_time())],
        )?;
        Ok(())
    })?;
    db.read_for_preparation(|tx| {
        let scope_read = ContextDurableRead::new(tx, "agent-a").scope_read()?;
        let reader = CachedScopedEvidenceReader::new(
            tx,
            sc.clone(),
            &scope_read,
            ScopeLiveness::ActiveOnly,
            None,
        )?;
        assert_eq!(reader.assigned_turn_for_message("msg-late")?, None);
        Ok(())
    })?;

    // Commit `turn-2` in scope without touching `messages` -> cached `msg-late` hit sees live `Some("turn-2")`!
    let stats_before = db.evidence_cache().stats();
    db.transaction(|tx| {
        let mut t2 = TurnRecord::new("agent-a", "turn-2", 2);
        t2.owner = Some(TurnOwner::AgentLifecycle {
            agent_id: "agent-a".into(),
        });
        upsert_turn_record_tx(tx, &t2)?;
        let stored_t2 = ContextDurableRead::new(tx, "agent-a")
            .turn_by_id("turn-2")?
            .context("turn-2")?;
        register_committed_input_evidence_tx(tx, &sc, &[CanonicalInputEvidence::Turn(stored_t2)])?;
        Ok(())
    })?;
    db.read_for_preparation(|tx| {
        let scope_read = ContextDurableRead::new(tx, "agent-a").scope_read()?;
        let reader = CachedScopedEvidenceReader::new(
            tx,
            sc.clone(),
            &scope_read,
            ScopeLiveness::ActiveOnly,
            None,
        )?;
        assert_eq!(
            reader.assigned_turn_for_message("msg-late")?,
            Some("turn-2".to_owned())
        );
        Ok(())
    })?;
    let stats_after = db.evidence_cache().stats();
    assert_eq!(
        stats_after.misses, stats_before.misses,
        "msg-late body must hit VersionedEvidenceCache while observing live turn assignment"
    );
    assert_eq!(stats_after.hits, stats_before.hits + 1);

    // 1. Full `delete_turn_content` on `turn-1` prunes `turn-1`, `tr-1`, and `msg-1`
    // via `input_evidence_prune_tombstones` and evicts cached agent bodies.
    let deletion = delete_turn_content(
        &db,
        "agent-a",
        "turn-1",
        None,
        fixture_time() + chrono::Duration::seconds(30),
    )?
    .expect("turn deletion should succeed");
    assert!(!deletion.already_deleted);
    assert!(!db.evidence_cache().contains_any_for_agent("agent-a"));

    let t2_before = db.read_for_preparation(|tx| {
        let scope_read = ContextDurableRead::new(tx, "agent-a").scope_read()?;
        let reader = CachedScopedEvidenceReader::new(
            tx,
            sc.clone(),
            &scope_read,
            ScopeLiveness::ActiveOnly,
            None,
        )?;
        assert!(reader.turn_by_id("turn-1")?.is_none());
        assert!(reader.is_tombstoned(&Key::new(Family::Turn, "turn-1"))?);
        assert!(reader.transcript_by_id("tr-1")?.is_none());
        assert_eq!(
            reader.assigned_turn_for_message("msg-1")?,
            None,
            "assigned turn pointing to a tombstoned turn must resolve to None"
        );
        let t2 = reader.turn_by_id("turn-2")?.context("warm turn-2")?;
        assert!(t2.terminal.is_none());
        Ok(t2)
    })?;

    // 2. Partial Turn revision/redaction update on `turn-2` (bumping
    // `conversation_turn_revisions` + `content_deleted_at` while keeping
    // `turn_records.input_evidence_revision` unchanged) deterministically misses
    // the old Turn version vector and loads the updated TurnRecord from SQLite.
    let ts = holon_storage::codec::timestamp(fixture_time() + chrono::Duration::seconds(45));
    db.transaction(|tx| {
        let mut updated = t2_before.clone();
        updated.terminal = Some(TurnTerminalSummary {
            kind: TurnTerminalKind::Completed,
            completed_at: fixture_time() + chrono::Duration::seconds(45),
            reason: Some("settled_and_redacted_v2".into()),
            no_brief_reason: None,
            duration_ms: 9,
        });
        tx.execute(
            "UPDATE turn_records
                SET terminal_kind = 'completed',
                    completed_at = ?2,
                    content_deleted_at = ?2,
                    payload_json = ?3
              WHERE agent_id = 'agent-a' AND turn_id = ?1",
            params!["turn-2", ts, serde_json::to_string(&updated)?],
        )?;
        tx.execute(
            "INSERT INTO conversation_turn_revisions
                (agent_id, turn_id, summary_revision, detail_revision, result_settled, updated_at)
             VALUES ('agent-a', 'turn-2', 2, 2, 1, ?1)
             ON CONFLICT(agent_id, turn_id) DO UPDATE SET
                summary_revision = summary_revision + 1,
                detail_revision = detail_revision + 1,
                result_settled = 1,
                updated_at = excluded.updated_at",
            params![ts],
        )?;
        Ok(())
    })?;
    db.read_for_preparation(|tx| {
        let scope_read = ContextDurableRead::new(tx, "agent-a").scope_read()?;
        let reader = CachedScopedEvidenceReader::new(
            tx,
            sc.clone(),
            &scope_read,
            ScopeLiveness::ActiveOnly,
            None,
        )?;
        let t2 = reader.turn_by_id("turn-2")?.context("updated turn-2")?;
        assert_eq!(
            t2.terminal.as_ref().and_then(|t| t.reason.as_deref()),
            Some("settled_and_redacted_v2")
        );
        Ok(())
    })?;
    Ok(())
}

#[test]
fn stage2a_pre_begin_read_gen_blocks_stale_reader_resurrection() -> Result<()> {
    let (_dir, db) = open_seeded_db(1)?;
    let sc = scope("agent-a", 1);

    db.transaction(|tx| {
        let (tr_old, _) = append_transcript_entry_tx(
            tx,
            &make_transcript(
                "agent-a",
                "tr-pruned",
                Some("turn-1"),
                TranscriptEntryKind::AssistantRound,
                None,
                1,
                "ephemeral body",
            ),
        )?;
        let (tr_live, _) = append_transcript_entry_tx(
            tx,
            &make_transcript(
                "agent-a",
                "tr-live",
                Some("turn-1"),
                TranscriptEntryKind::AssistantRound,
                None,
                2,
                "surviving body",
            ),
        )?;
        register_committed_input_evidence_tx(
            tx,
            &sc,
            &[
                CanonicalInputEvidence::Transcript(tr_old),
                CanonicalInputEvidence::Transcript(tr_live),
            ],
        )?;
        Ok(())
    })?;
    db.evidence_cache().clear_all();

    let (pinned_tx, pinned_rx) = mpsc::channel();
    let (resume_tx, resume_rx) = mpsc::channel();
    let db_reader = db.clone();
    let sc_reader = sc.clone();
    let handle = std::thread::spawn(move || -> Result<Vec<TranscriptEntry>> {
        db_reader.read_for_preparation(|tx| {
            // Pin WAL read mark on `S_old` before writer prunes `tr-pruned`.
            let scope_read = ContextDurableRead::new(tx, "agent-a").scope_read()?;
            pinned_tx.send(()).expect("signal pinned WAL snapshot");
            resume_rx
                .recv_timeout(std::time::Duration::from_secs(10))
                .expect("await writer prune");
            let reader = CachedScopedEvidenceReader::new(
                tx,
                sc_reader,
                &scope_read,
                ScopeLiveness::ActiveOnly,
                None,
            )?;
            reader.transcript(10)
        })
    });

    pinned_rx
        .recv_timeout(std::time::Duration::from_secs(10))
        .expect("reader pinned pre-prune WAL snapshot");

    let stale_before = db.evidence_cache().stats().stale_drops;
    db.transaction(|tx| {
        let _ = prune_input_evidence_for_test_tx(
            tx,
            &sc,
            &[Key::new(Family::Transcript, "tr-pruned")],
        )?;
        Ok(())
    })?;
    db.evidence_cache()
        .evict_scoped_keys(&sc, &[Key::new(Family::Transcript, "tr-pruned")]);

    resume_tx.send(()).expect("resume stale reader");
    let stale_entries = handle.join().expect("reader thread panicked")?;
    assert_eq!(stale_entries.len(), 2);
    assert!(
        !db.evidence_cache()
            .contains_any_for_record("agent-a", Family::Transcript, "tr-pruned"),
        "pre-BEGIN read_gen must drop pruned transcript from re-entering VersionedEvidenceCache"
    );
    assert!(
        db.evidence_cache()
            .contains_any_for_record("agent-a", Family::Transcript, "tr-live"),
        "unpruned live sibling record remains cacheable"
    );
    assert!(db.evidence_cache().stats().stale_drops > stale_before);

    // Subsequent reader observes only `tr-live`.
    db.read_for_preparation(|tx| {
        let scope_read = ContextDurableRead::new(tx, "agent-a").scope_read()?;
        let reader = CachedScopedEvidenceReader::new(
            tx,
            sc.clone(),
            &scope_read,
            ScopeLiveness::ActiveOnly,
            None,
        )?;
        let entries = reader.transcript(10)?;
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].id, "tr-live");
        Ok(())
    })?;
    Ok(())
}

#[test]
fn stage2a_fences_control_work_and_task_publication_revisions() -> Result<()> {
    let (_dir, db) = open_seeded_db(1)?;
    let sc = scope("agent-a", 1);

    db.transaction(|tx| {
        tx.execute(
            "INSERT INTO work_domain_current(agent_id, revision, coverage_json)
             VALUES ('agent-a', 5, '{\"revision\":5}')",
            [],
        )?;
        tx.execute(
            "INSERT INTO task_domain_current(agent_id, revision, coverage_json)
             VALUES ('agent-a', 7, '{\"revision\":7}')",
            [],
        )?;
        Ok(())
    })?;

    db.read_for_preparation(|tx| {
        let scope_read = ContextDurableRead::new(tx, "agent-a").scope_read()?;

        // 1. Control revision mismatch is detected inside the DEFERRED transaction.
        let ctrl_err = match CachedScopedEvidenceReader::new(
            tx,
            sc.clone(),
            &scope_read,
            ScopeLiveness::ActiveOnly,
            Some(99),
        ) {
            Ok(_) => anyhow::bail!("expected ControlRevisionMismatch"),
            Err(err) => err,
        };
        assert!(matches!(
            ctrl_err.downcast_ref::<ScopedEvidenceReadError>(),
            Some(ScopedEvidenceReadError::ControlRevisionMismatch {
                expected: 99,
                actual: Some(1),
                ..
            })
        ));

        // 2. Cross-domain Work and Task publication revision verification.
        let state = AgentState::new("agent-a");
        let work_ok = empty_captured_work(&sc, 5);
        let work_stale = empty_captured_work(&sc, 4);
        let reader = CachedScopedEvidenceReader::new(
            tx,
            sc.clone(),
            &scope_read,
            ScopeLiveness::ActiveOnly,
            Some(1),
        )?
        .with_captured_work(&work_ok, &state, &[], None)?;
        let work_err = match CachedScopedEvidenceReader::new(
            tx,
            sc.clone(),
            &scope_read,
            ScopeLiveness::ActiveOnly,
            Some(1),
        )?
        .with_captured_work(&work_stale, &state, &[], None)
        {
            Ok(_) => anyhow::bail!("expected WorkPublicationMismatch"),
            Err(err) => err,
        };
        assert!(matches!(
            work_err.downcast_ref::<ScopedEvidenceReadError>(),
            Some(ScopedEvidenceReadError::WorkPublicationMismatch {
                expected: 4,
                actual: Some(5),
                ..
            })
        ));

        let make_tasks = |rev: u64| CapturedTasks {
            scope: sc.clone(),
            revision: rev,
            coverage: TaskCoverage {
                revision: rev,
                stop: Default::default(),
                status: Default::default(),
                query: Default::default(),
                running: Default::default(),
                recovery_sources: Default::default(),
                recovery_at: None,
                active_complete: true,
                unsettled_complete: true,
                active_task_ids: Default::default(),
                unsettled_result_ids: Default::default(),
                task_metadata: Default::default(),
                result_metadata: Default::default(),
                result_dependencies: Default::default(),
                task_result_ids: Default::default(),
                activation_result_ids: Default::default(),
                reply_result_ids: Default::default(),
                required_keys: Default::default(),
                observations: Default::default(),
                terminal: TaskHistoryCoverage {
                    limit: 0,
                    keys: Vec::new(),
                    is_exhaustive: true,
                },
            },
            records: Vec::new(),
            stop_records: Vec::new(),
        };
        let tasks_ok = make_tasks(7);
        let tasks_stale = make_tasks(6);
        let _ = reader.with_captured_tasks(&tasks_ok)?;
        let task_err = match CachedScopedEvidenceReader::new(
            tx,
            sc.clone(),
            &scope_read,
            ScopeLiveness::ActiveOnly,
            Some(1),
        )?
        .with_captured_tasks(&tasks_stale)
        {
            Ok(_) => anyhow::bail!("expected TaskPublicationMismatch"),
            Err(err) => err,
        };
        assert!(matches!(
            task_err.downcast_ref::<ScopedEvidenceReadError>(),
            Some(ScopedEvidenceReadError::TaskPublicationMismatch {
                expected: 6,
                actual: Some(7),
                ..
            })
        ));
        Ok(())
    })?;

    // 3. Deleting lifecycle posture rejects ActiveOnly admission while permitting ActiveOrDeletingRecovery.
    db.transaction(|tx| {
        seed_agent_with_incarnation_tx(tx, "agent-a", 1, AgentRegistryStatus::Deleting)
    })?;
    db.read_for_preparation(|tx| {
        let scope_read = ContextDurableRead::new(tx, "agent-a").scope_read()?;
        let active_err = match CachedScopedEvidenceReader::new(
            tx,
            sc.clone(),
            &scope_read,
            ScopeLiveness::ActiveOnly,
            None,
        ) {
            Ok(_) => anyhow::bail!("Deleting posture must reject ActiveOnly reader"),
            Err(err) => err,
        };
        assert!(matches!(
            active_err.downcast_ref::<ScopedEvidenceReadError>(),
            Some(ScopedEvidenceReadError::RetiredScope { .. })
        ));

        let _recovery_ok = CachedScopedEvidenceReader::new(
            tx,
            sc.clone(),
            &scope_read,
            ScopeLiveness::ActiveOrDeletingRecovery,
            None,
        )?;
        Ok(())
    })?;
    Ok(())
}
