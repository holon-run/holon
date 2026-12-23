use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Instant;

use anyhow::{Context, Result};
use chrono::{TimeZone, Utc};
use rusqlite::params;
use sha2::{Digest, Sha256};

use super::{CachedEvidenceEntry, EvidenceBodyVersion, VersionedEvidenceKey};
use crate::diagnostics::attribution;
use crate::runtime::resident_input_evidence::{
    CapturedInputEvidence, EvidenceLocator, InputEvidenceFamily as Family, InputEvidenceKey as Key,
    InputEvidenceScope, InputWindowSelector, PreparedInputEvidence, QualifiedInputEvidence,
};
use crate::runtime::versioned_domain::ScopeLiveness;
use crate::runtime_db::context_inputs::ContextDurableRead;
use crate::runtime_db::evidence::{
    append_message_tx, append_transcript_entry_tx, insert_brief_evidence_tx,
    insert_tool_evidence_tx, upsert_agent_identity_tx, upsert_agent_state_at_tx,
};
use crate::runtime_db::input_evidence_snapshot::{
    load_input_evidence_with_scope_read_for_source_tx, register_committed_input_evidence_tx,
    CanonicalInputEvidence, InputEvidenceBootstrapSnapshot, InputEvidenceLoadRequest,
    InputPreparationSource, InputWindowRequest,
};
use crate::runtime_db::repositories::upsert_turn_record_tx;
use crate::runtime_db::retention::RuntimeDbRetentionPolicy;
use crate::runtime_db::turn_content_deletion::delete_turn_content;
use crate::runtime_db::RuntimeDb;
use crate::types::{
    AgentIdentityRecord, AgentKind, AgentOwnership, AgentProfilePreset, AgentState,
    AgentVisibility, AuthorityClass, BriefKind, BriefRecord, MessageBody, MessageEnvelope,
    MessageKind, MessageOrigin, Priority, ToolExecutionRecord, ToolExecutionStatus,
    TranscriptEntry, TranscriptEntryKind, TurnOwner, TurnRecord, TurnTerminalKind,
    TurnTerminalSummary,
};

fn fixture_time() -> chrono::DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 22, 12, 0, 0)
        .single()
        .expect("valid timestamp")
}

fn scope(agent_id: &str) -> InputEvidenceScope {
    InputEvidenceScope {
        agent_id: agent_id.to_owned(),
        identity_incarnation: 1,
    }
}

fn seed_agent_tx(tx: &rusqlite::Transaction<'_>, agent_id: &str) -> Result<()> {
    let mut identity = AgentIdentityRecord::new(
        agent_id,
        AgentKind::Named,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    identity.created_at = fixture_time();
    identity.updated_at = fixture_time();
    upsert_agent_identity_tx(tx, &identity)?;
    let state = AgentState::new(agent_id);
    upsert_agent_state_at_tx(tx, &state, fixture_time())?;
    Ok(())
}

fn open_seeded_db() -> Result<(tempfile::TempDir, RuntimeDb)> {
    let dir = tempfile::tempdir()?;
    let db = RuntimeDb::open_and_migrate(
        dir.path().join("runtime.sqlite"),
        dir.path().join("runtime.lock"),
    )?;
    db.transaction(|tx| seed_agent_tx(tx, "agent-a"))?;
    Ok((dir, db))
}

fn make_message(agent_id: &str, id: &str, text: &str) -> MessageEnvelope {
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
    value.created_at = fixture_time();
    value
}

fn make_transcript(
    agent_id: &str,
    id: &str,
    turn_id: Option<&str>,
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
        TranscriptEntryKind::IncomingMessage,
        None,
        None,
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

fn make_brief(agent_id: &str, id: &str, turn_id: &str, text: &str) -> BriefRecord {
    let mut brief = BriefRecord::new(agent_id, BriefKind::Ack, text, None, None);
    brief.id = id.to_owned();
    brief.turn_id = Some(turn_id.to_owned());
    brief.created_at = fixture_time();
    brief
}

fn prepare_via_reader(
    db: &RuntimeDb,
    agent_id: &str,
    request: &InputEvidenceLoadRequest,
) -> Result<CapturedInputEvidence> {
    let sc = scope(agent_id);
    let snapshot = db.read_for_preparation_labelled("test.phase1_cache", |tx| {
        let read = ContextDurableRead::new(tx, agent_id).scope_read()?;
        load_input_evidence_with_scope_read_for_source_tx(
            tx,
            &sc,
            request.borrowed(),
            ScopeLiveness::ActiveOnly,
            read,
            Some(InputPreparationSource::OwnerChange),
        )
    })?;
    let InputEvidenceBootstrapSnapshot::Current(current) = snapshot else {
        anyhow::bail!("expected current snapshot");
    };
    current.resident.capture()
}

fn assert_captured_equal(left: &CapturedInputEvidence, right: &CapturedInputEvidence) {
    assert_eq!(left.scope, right.scope);
    assert_eq!(left.windows, right.windows);
    assert_eq!(left.unavailable, right.unavailable);
    assert_eq!(left.turn_transcript_keys, right.turn_transcript_keys);
    assert_eq!(left.message_turn_keys, right.message_turn_keys);
    assert_eq!(left.records.len(), right.records.len());
    for (l, r) in left.records.iter().zip(right.records.iter()) {
        assert_eq!(l.as_ref(), r.as_ref());
    }
}

#[test]
fn phase1_hit_miss_and_live_message_assignment_produce_identical_snapshots() -> Result<()> {
    let (_dir, mut db) = open_seeded_db()?;
    let sc = scope("agent-a");

    db.transaction(|tx| {
        let (m1, _) =
            append_message_tx(tx, &make_message("agent-a", "msg-1", "first operator msg"))?;
        let (m2, _) = append_message_tx(
            tx,
            &make_message("agent-a", "msg-unassigned", "pending msg"),
        )?;
        let tool1 = make_tool("agent-a", "tool-1", Some("turn-1"), 1, 32 * 1024);
        insert_tool_evidence_tx(tx, &tool1)?;
        let brief1 = make_brief("agent-a", "brief-1", "turn-1", "progress note");
        insert_brief_evidence_tx(tx, &brief1)?;
        let (tr1, _) = append_transcript_entry_tx(
            tx,
            &make_transcript("agent-a", "tr-1", Some("turn-1"), 1, "thinking..."),
        )?;

        let mut turn1 = TurnRecord::new("agent-a", "turn-1", 1);
        turn1.owner = Some(TurnOwner::AgentLifecycle {
            agent_id: "agent-a".into(),
        });
        turn1.input_message_ids = vec!["msg-1".into()];
        turn1.tool_execution_ids = vec!["tool-1".into()];
        turn1.produced_brief_ids = vec!["brief-1".into()];
        turn1.terminal = Some(TurnTerminalSummary {
            kind: TurnTerminalKind::Completed,
            completed_at: fixture_time(),
            reason: None,
            no_brief_reason: None,
            duration_ms: 0,
        });
        upsert_turn_record_tx(tx, &turn1)?;
        let stored_turn = ContextDurableRead::new(tx, "agent-a")
            .turn_by_id("turn-1")?
            .context("turn-1")?;

        register_committed_input_evidence_tx(
            tx,
            &sc,
            &[
                CanonicalInputEvidence::Message(m1),
                CanonicalInputEvidence::Message(m2),
                CanonicalInputEvidence::ToolExecution(tool1),
                CanonicalInputEvidence::Brief(brief1),
                CanonicalInputEvidence::Transcript(tr1),
                CanonicalInputEvidence::Turn(stored_turn),
            ],
        )?;
        Ok(())
    })?;

    let request = InputEvidenceLoadRequest {
        query: None,
        selected_completion_brief_ids: Default::default(),
        interrupted_sources: Default::default(),
        windows: vec![
            InputWindowRequest {
                selector: InputWindowSelector::GlobalTurns,
                limit: 8,
            },
            InputWindowRequest {
                selector: InputWindowSelector::RecentTranscript,
                limit: 16,
            },
        ],
        mandatory_roots: BTreeSet::from([Key::new(Family::Message, "msg-unassigned")]),
        record_limit: 512,
        byte_limit: 4 * 1024 * 1024,
    };

    // 1. Cold pass populates cache (all misses).
    let cold = prepare_via_reader(&db, "agent-a", &request)?;
    let stats_after_cold = db.evidence_cache().stats();
    assert_eq!(stats_after_cold.hits, 0);
    assert_eq!(stats_after_cold.misses, 6);
    assert_eq!(stats_after_cold.puts, 6);
    assert_eq!(stats_after_cold.resident_entries, 6);
    assert_eq!(cold.message_turn_keys.get("msg-unassigned"), Some(&None));

    // 2. Warm pass hits 100% in memory and produces bit-identical output.
    let warm = prepare_via_reader(&db, "agent-a", &request)?;
    let stats_after_warm = db.evidence_cache().stats();
    assert_eq!(stats_after_warm.hits, 6);
    assert_eq!(stats_after_warm.misses, 6);
    assert_captured_equal(&cold, &warm);

    // 3. Compare against completely disabled cache (`max_bytes = 0`).
    db.configure_evidence_cache_for_tests(0, 0);
    let uncached = prepare_via_reader(&db, "agent-a", &request)?;
    assert_captured_equal(&cold, &uncached);

    // 4. Re-enable cache, warm all 6 records, then attach `msg-unassigned` to a
    // new `turn-2` via `conversation_input_assignments` WITHOUT mutating the
    // `messages` row itself. Verify `msg-unassigned` hits the body cache (6 hits,
    // 1 miss for `turn-2`) while picking up its new live `message_turn_keys` linkage!
    db.configure_evidence_cache_for_tests(16 * 1024 * 1024, 1024 * 1024);
    let _ = prepare_via_reader(&db, "agent-a", &request)?;
    db.transaction(|tx| {
        let mut turn2 = TurnRecord::new("agent-a", "turn-2", 2);
        turn2.owner = Some(TurnOwner::AgentLifecycle {
            agent_id: "agent-a".into(),
        });
        upsert_turn_record_tx(tx, &turn2)?;
        tx.execute(
            "INSERT INTO conversation_input_assignments
                (message_id, agent_id, turn_id, revision, assigned_at)
             VALUES ('msg-unassigned', 'agent-a', 'turn-2', 1, ?1)",
            params![holon_storage::codec::timestamp(fixture_time())],
        )?;
        let stored_turn2 = ContextDurableRead::new(tx, "agent-a")
            .turn_by_id("turn-2")?
            .context("turn-2")?;
        register_committed_input_evidence_tx(
            tx,
            &sc,
            &[CanonicalInputEvidence::Turn(stored_turn2)],
        )?;
        Ok(())
    })?;

    let before_partial = db.evidence_cache().stats();
    let after_assignment = prepare_via_reader(&db, "agent-a", &request)?;
    let after_partial = db.evidence_cache().stats();
    // All 6 previously cached records hit (including `msg-unassigned`!), only `turn-2` misses.
    assert_eq!(after_partial.hits - before_partial.hits, 6);
    assert_eq!(after_partial.misses - before_partial.misses, 1);
    assert_eq!(
        after_assignment.message_turn_keys.get("msg-unassigned"),
        Some(&Some("turn-2".to_owned()))
    );
    Ok(())
}

#[test]
fn phase1_revision_and_conversation_turn_revision_mismatch_reload_from_sqlite() -> Result<()> {
    let (_dir, db) = open_seeded_db()?;
    let sc = scope("agent-a");

    db.transaction(|tx| {
        let (m1, _) = append_message_tx(tx, &make_message("agent-a", "msg-rev", "v1 body"))?;
        let mut turn = TurnRecord::new("agent-a", "turn-rev", 1);
        turn.owner = Some(TurnOwner::AgentLifecycle {
            agent_id: "agent-a".into(),
        });
        turn.input_message_ids = vec!["msg-rev".into()];
        upsert_turn_record_tx(tx, &turn)?;
        let stored_turn = ContextDurableRead::new(tx, "agent-a")
            .turn_by_id("turn-rev")?
            .context("turn-rev")?;
        register_committed_input_evidence_tx(
            tx,
            &sc,
            &[
                CanonicalInputEvidence::Message(m1),
                CanonicalInputEvidence::Turn(stored_turn),
            ],
        )?;
        Ok(())
    })?;

    let request = InputEvidenceLoadRequest {
        query: None,
        selected_completion_brief_ids: Default::default(),
        interrupted_sources: Default::default(),
        windows: vec![InputWindowRequest {
            selector: InputWindowSelector::GlobalTurns,
            limit: 4,
        }],
        mandatory_roots: Default::default(),
        record_limit: 64,
        byte_limit: 1024 * 1024,
    };

    // Warm cache at v1.
    let initial = prepare_via_reader(&db, "agent-a", &request)?;
    let initial_turn = initial
        .lookup(&Key::new(Family::Turn, "turn-rev"))?
        .context("initial turn")?;
    let PreparedInputEvidence::Turn(ref t_v1) = initial_turn.record else {
        panic!("expected turn");
    };
    assert!(t_v1.terminal.is_none());

    // Case A: Mutate Turn payload and bump ONLY `conversation_turn_revisions`
    // (leaving `turn_records.input_evidence_revision` unchanged at 1!).
    db.transaction(|tx| {
        let mut updated = t_v1.clone();
        updated.terminal = Some(TurnTerminalSummary {
            kind: TurnTerminalKind::Completed,
            completed_at: fixture_time(),
            reason: Some("settled_via_turn_revision".into()),
            no_brief_reason: None,
            duration_ms: 0,
        });
        tx.execute(
            "UPDATE turn_records
                SET terminal_kind = 'completed',
                    completed_at = ?2,
                    payload_json = ?3
              WHERE agent_id = 'agent-a' AND turn_id = ?1",
            params![
                "turn-rev",
                holon_storage::codec::timestamp(fixture_time()),
                serde_json::to_string(&updated)?
            ],
        )?;
        tx.execute(
            "INSERT INTO conversation_turn_revisions
                (agent_id, turn_id, summary_revision, detail_revision, result_settled, updated_at)
             VALUES ('agent-a', 'turn-rev', 2, 2, 1, ?1)
             ON CONFLICT(agent_id, turn_id) DO UPDATE SET
                summary_revision = summary_revision + 1,
                detail_revision = detail_revision + 1,
                result_settled = 1",
            params![holon_storage::codec::timestamp(fixture_time())],
        )?;
        Ok(())
    })?;

    let stats_before = db.evidence_cache().stats();
    let after_turn_rev = prepare_via_reader(&db, "agent-a", &request)?;
    let stats_after = db.evidence_cache().stats();
    assert_eq!(
        stats_after.misses - stats_before.misses,
        1,
        "Turn must miss cache when conversation_turn_revisions advances"
    );
    let reloaded_turn = after_turn_rev
        .lookup(&Key::new(Family::Turn, "turn-rev"))?
        .context("reloaded turn")?;
    let PreparedInputEvidence::Turn(ref t_v2) = reloaded_turn.record else {
        panic!("expected turn");
    };
    assert_eq!(
        t_v2.terminal.as_ref().and_then(|s| s.reason.as_deref()),
        Some("settled_via_turn_revision")
    );

    // Case B: Advance `messages.input_evidence_revision` + `content_hash` -> misses and reloads.
    db.transaction(|tx| {
        let updated_msg = make_message("agent-a", "msg-rev", "v2 updated body");
        let payload = serde_json::to_string(&updated_msg)?;
        let hash = format!("{:x}", Sha256::digest(payload.as_bytes()));
        tx.execute(
            "UPDATE messages
                SET payload_json = ?2,
                    content_hash = ?3,
                    input_evidence_revision = input_evidence_revision + 1
              WHERE agent_id = 'agent-a' AND evidence_id = ?1",
            params!["msg-rev", payload, hash],
        )?;
        Ok(())
    })?;

    let after_msg_rev = prepare_via_reader(&db, "agent-a", &request)?;
    let reloaded_msg = after_msg_rev
        .lookup(&Key::new(Family::Message, "msg-rev"))?
        .context("reloaded msg")?;
    let PreparedInputEvidence::Message(ref m_v2) = reloaded_msg.record else {
        panic!("expected message");
    };
    assert_eq!(
        m_v2.body,
        MessageBody::Text {
            text: "v2 updated body".into()
        }
    );
    Ok(())
}

#[test]
fn phase1_retention_turn_deletion_agent_deletion_and_anti_resurrection_leave_no_residual_bodies(
) -> Result<()> {
    let (_dir, db) = open_seeded_db()?;
    let sc = scope("agent-a");
    let old_time = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).single().unwrap();

    db.transaction(|tx| {
        // Turnless expired transcript & tool rows eligible for online retention pruning.
        let mut tr_expired =
            make_transcript("agent-a", "tr-expired", None, 1, "expired transcript");
        tr_expired.created_at = old_time;
        let (tr_expired, _) = append_transcript_entry_tx(tx, &tr_expired)?;

        let mut tool_expired = make_tool("agent-a", "tool-expired", None, 1, 1024);
        tool_expired.created_at = old_time;
        tool_expired.completed_at = Some(old_time);
        insert_tool_evidence_tx(tx, &tool_expired)?;

        register_committed_input_evidence_tx(
            tx,
            &sc,
            &[
                CanonicalInputEvidence::Transcript(tr_expired),
                CanonicalInputEvidence::ToolExecution(tool_expired),
            ],
        )?;

        // Two settled turns for turn-content deletion and agent deletion checks.
        for (idx, ts) in [(1u64, old_time), (2u64, fixture_time())] {
            let msg_id = format!("msg-del-{idx}");
            let tr_id = format!("tr-del-{idx}");
            let tool_id = format!("tool-del-{idx}");
            let turn_id = format!("turn-del-{idx}");

            let mut msg = make_message("agent-a", &msg_id, &format!("secret message {idx}"));
            msg.created_at = ts;
            let (m, _) = append_message_tx(tx, &msg)?;

            let mut tr = make_transcript(
                "agent-a",
                &tr_id,
                Some(&turn_id),
                idx + 10,
                &format!("secret transcript {idx}"),
            );
            tr.created_at = ts;
            let (tr, _) = append_transcript_entry_tx(tx, &tr)?;

            let mut tool = make_tool("agent-a", &tool_id, Some(&turn_id), idx, 1024);
            tool.created_at = ts;
            tool.completed_at = Some(ts);
            insert_tool_evidence_tx(tx, &tool)?;

            let mut turn = TurnRecord::new("agent-a", &turn_id, idx);
            turn.created_at = ts;
            turn.owner = Some(TurnOwner::AgentLifecycle {
                agent_id: "agent-a".into(),
            });
            turn.input_message_ids = vec![msg_id];
            turn.tool_execution_ids = vec![tool_id];
            turn.terminal = Some(TurnTerminalSummary {
                kind: TurnTerminalKind::Completed,
                completed_at: ts,
                reason: None,
                no_brief_reason: None,
                duration_ms: 0,
            });
            upsert_turn_record_tx(tx, &turn)?;
            let stored_turn = ContextDurableRead::new(tx, "agent-a")
                .turn_by_id(&turn_id)?
                .context("stored turn")?;

            register_committed_input_evidence_tx(
                tx,
                &sc,
                &[
                    CanonicalInputEvidence::Message(m),
                    CanonicalInputEvidence::Transcript(tr),
                    CanonicalInputEvidence::ToolExecution(tool),
                    CanonicalInputEvidence::Turn(stored_turn),
                ],
            )?;
        }
        Ok(())
    })?;

    let request = InputEvidenceLoadRequest {
        query: None,
        selected_completion_brief_ids: Default::default(),
        interrupted_sources: Default::default(),
        windows: vec![
            InputWindowRequest {
                selector: InputWindowSelector::GlobalTurns,
                limit: 8,
            },
            InputWindowRequest {
                selector: InputWindowSelector::RecentTranscript,
                limit: 16,
            },
            InputWindowRequest {
                selector: InputWindowSelector::RecentTools,
                limit: 16,
            },
        ],
        mandatory_roots: Default::default(),
        record_limit: 128,
        byte_limit: 1024 * 1024,
    };

    // Warm all 10 records into VersionedEvidenceCache.
    let warmed = prepare_via_reader(&db, "agent-a", &request)?;
    assert_eq!(warmed.records.len(), 10);
    assert!(db.evidence_cache().contains_any_for_record(
        "agent-a",
        Family::Transcript,
        "tr-expired"
    ));
    assert!(db.evidence_cache().contains_any_for_record(
        "agent-a",
        Family::ToolExecution,
        "tool-expired"
    ));

    // 1. Online scoped retention prunes expired transcript/tool rows and evicts them from cache.
    let mut policy = RuntimeDbRetentionPolicy::default();
    policy.enabled = true;
    policy.transcript_entries_days = 7;
    policy.tool_executions_days = 7;
    policy.transcript_entries_min_rows = 1;
    policy.tool_executions_min_rows = 1;
    let retention = db.commit_retention_pass_in_scopes(policy, fixture_time(), &[sc.clone()])?;
    assert!(
        retention.committed.report.transcript_entries.deleted_rows >= 1
            && retention.committed.report.tool_executions.deleted_rows >= 1,
        "expected retention to prune expired transcript and tool rows, got report: {:?}",
        retention.committed.report
    );
    assert!(
        !db.evidence_cache()
            .contains_any_for_record("agent-a", Family::Transcript, "tr-expired"),
        "pruned transcript body must be evicted from VersionedEvidenceCache"
    );
    assert!(
        !db.evidence_cache().contains_any_for_record(
            "agent-a",
            Family::ToolExecution,
            "tool-expired"
        ),
        "pruned tool projection must be evicted from VersionedEvidenceCache"
    );

    // 2. Turn content deletion on turn-del-2 purges pre-redaction bodies from cache.
    assert!(db
        .evidence_cache()
        .contains_any_for_record("agent-a", Family::Turn, "turn-del-2"));
    let deletion = delete_turn_content(&db, "agent-a", "turn-del-2", None, fixture_time())?
        .expect("turn deletion must succeed");
    assert!(!deletion.already_deleted);
    assert!(
        !db.evidence_cache().contains_any_for_agent("agent-a"),
        "turn content deletion must leave zero cached bodies for agent-a"
    );

    // 3. Re-warm remaining turn-del-1, then begin agent deletion -> zero cached bodies remain,
    // and a concurrent pre-deletion reader (`stale_read_gen`) cannot resurrect an entry!
    let _ = prepare_via_reader(&db, "agent-a", &request)?;
    assert!(db.evidence_cache().contains_any_for_agent("agent-a"));

    let stale_read_gen = db.evidence_cache().current_generation();
    let sample_entry = CachedEvidenceEntry {
        qualified: Arc::new(QualifiedInputEvidence {
            locator: EvidenceLocator {
                scope: sc.clone(),
                key: Key::new(Family::Message, "msg-del-1"),
                revision: 1,
                content_digest: "0".repeat(64),
            },
            record: PreparedInputEvidence::Message(make_message("agent-a", "msg-del-1", "stale")),
            created_at: holon_storage::codec::timestamp(old_time),
            order_sequence: Some(1),
            turn_index: None,
            owner: None,
            resident_bytes: 128,
            attempt_turn_keys: None,
        }),
        payload_bytes: 112,
    };

    let current_rev = db
        .agent_identities()
        .latest("agent-a")?
        .context("agent-a identity")?
        .revision;
    let (_identity, _job, created) =
        db.agent_deletions()
            .begin("agent-a", current_rev, "operator", false)?;
    assert!(created);
    assert!(
        !db.evidence_cache().contains_any_for_agent("agent-a"),
        "agent deletion begin must purge all cached bodies for agent-a"
    );

    // Attempt stale insertion from the pre-deletion reader snapshot.
    db.evidence_cache().put_if_uninvalidated(
        VersionedEvidenceKey {
            agent_id: "agent-a".into(),
            identity_incarnation: 1,
            family: Family::Message,
            record_id: "msg-del-1".into(),
            version: EvidenceBodyVersion::Hashed {
                input_evidence_revision: 1,
                content_hash: "0".repeat(64),
                sequence: Some(1),
                created_at: holon_storage::codec::timestamp(old_time),
                transcript_turn_id: None,
            },
        },
        sample_entry,
        stale_read_gen,
    );
    assert!(
        !db.evidence_cache().contains_any_for_agent("agent-a"),
        "anti-resurrection tombstone must reject stale pre-deletion reader insertion"
    );
    assert!(db.evidence_cache().stats().stale_drops >= 1);
    Ok(())
}

#[test]
fn phase1_cache_write_failures_oversized_entries_uncommitted_rollbacks_and_restart_fallback_cleanly(
) -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db_path = dir.path().join("runtime.sqlite");
    let lock_path = dir.path().join("runtime.lock");
    let sc = scope("agent-a");

    let baseline = {
        let mut db = RuntimeDb::open_and_migrate(&db_path, &lock_path)?;
        // Cap max_entry_bytes to 2 KiB so large messages bypass cache while small ones cache.
        db.configure_evidence_cache_for_tests(4 * 1024 * 1024, 2048);

        db.transaction(|tx| {
            seed_agent_tx(tx, "agent-a")?;
            let (small, _) = append_message_tx(tx, &make_message("agent-a", "msg-small", "tiny"))?;
            let (huge, _) = append_message_tx(
                tx,
                &make_message("agent-a", "msg-huge", &"H".repeat(8 * 1024)),
            )?;
            register_committed_input_evidence_tx(
                tx,
                &sc,
                &[
                    CanonicalInputEvidence::Message(small),
                    CanonicalInputEvidence::Message(huge),
                ],
            )?;
            Ok(())
        })?;

        let req = InputEvidenceLoadRequest {
            query: None,
            selected_completion_brief_ids: Default::default(),
            interrupted_sources: Default::default(),
            windows: Vec::new(),
            mandatory_roots: BTreeSet::from([
                Key::new(Family::Message, "msg-small"),
                Key::new(Family::Message, "msg-huge"),
            ]),
            record_limit: 32,
            byte_limit: 1024 * 1024,
        };

        // 1. Injected write failure never fails preparation or corrupts results.
        db.evidence_cache().set_fail_puts_for_tests(true);
        let failed_put_snapshot = prepare_via_reader(&db, "agent-a", &req)?;
        assert_eq!(failed_put_snapshot.records.len(), 2);
        assert_eq!(db.evidence_cache().stats().resident_entries, 0);
        assert_eq!(db.evidence_cache().stats().write_failures, 2);
        db.evidence_cache().set_fail_puts_for_tests(false);

        // 2. Normal run with 2 KiB per-entry cap: `msg-small` caches, `msg-huge` bypasses cleanly.
        let capped_snapshot = prepare_via_reader(&db, "agent-a", &req)?;
        assert_captured_equal(&failed_put_snapshot, &capped_snapshot);
        assert_eq!(db.evidence_cache().stats().resident_entries, 1);
        assert_eq!(db.evidence_cache().stats().bypassed_oversized, 1);

        // 3. Uncommitted writer transaction that rolls back MUST NOT populate cache.
        let rollback_err = db.transaction::<()>(|tx| {
            let (rolled_back, _) =
                append_message_tx(tx, &make_message("agent-a", "msg-rollback", "ghost"))?;
            register_committed_input_evidence_tx(
                tx,
                &sc,
                &[CanonicalInputEvidence::Message(rolled_back)],
            )?;
            let read = ContextDurableRead::new(tx, "agent-a").scope_read()?;
            let mut tx_req = req.clone();
            tx_req
                .mandatory_roots
                .insert(Key::new(Family::Message, "msg-rollback"));
            let _ = load_input_evidence_with_scope_read_for_source_tx(
                tx,
                &sc,
                tx_req.borrowed(),
                ScopeLiveness::ActiveOnly,
                read,
                Some(InputPreparationSource::OwnerChange),
            )?;
            anyhow::bail!("intentional rollback");
        });
        assert!(rollback_err.is_err());
        assert!(
            !db.evidence_cache().contains_any_for_record(
                "agent-a",
                Family::Message,
                "msg-rollback"
            ),
            "rolled-back writer transaction must never enter VersionedEvidenceCache"
        );

        // 4. Eviction fallback (`clear_all`) drops all cached entries safely.
        db.evidence_cache().set_force_evict_fallback_for_tests(true);
        db.evidence_cache()
            .evict_record("agent-a", Family::Message, "msg-small");
        assert_eq!(db.evidence_cache().stats().resident_entries, 0);
        assert_eq!(db.evidence_cache().stats().clear_fallbacks, 1);

        capped_snapshot
    };

    // 5. Cold restart (reopen RuntimeDb on the same SQLite file) starts empty and rebuilds identically.
    let reopened = RuntimeDb::open_and_migrate(&db_path, &lock_path)?;
    assert_eq!(reopened.evidence_cache().stats().resident_entries, 0);
    let req = InputEvidenceLoadRequest {
        query: None,
        selected_completion_brief_ids: Default::default(),
        interrupted_sources: Default::default(),
        windows: Vec::new(),
        mandatory_roots: BTreeSet::from([
            Key::new(Family::Message, "msg-small"),
            Key::new(Family::Message, "msg-huge"),
        ]),
        record_limit: 32,
        byte_limit: 1024 * 1024,
    };
    let rebuilt = prepare_via_reader(&reopened, "agent-a", &req)?;
    assert_captured_equal(&baseline, &rebuilt);
    assert_eq!(reopened.evidence_cache().stats().resident_entries, 2);
    Ok(())
}

fn stage_count(name: &str) -> u64 {
    attribution::snapshot()
        .into_iter()
        .find(|stage| stage.name == name)
        .map(|stage| stage.count)
        .unwrap_or(0)
}

#[test]
fn phase1_focused_benchmark_owner_change_cpu_and_decode_reduction() -> Result<()> {
    let (_dir, mut db) = open_seeded_db()?;
    let sc = scope("agent-a");

    // Seed a realistic multi-hundred-record agent history:
    // 40 turns, 80 messages, 240 transcript entries (~2 KiB each),
    // 160 tool executions (~32 KiB raw stdout each = ~5.1 MiB raw tool JSON), 40 briefs
    // => 560 total qualified records closed over by GlobalTurns + RecentTranscript + RecentTools.
    db.transaction(|tx| {
        let mut records = Vec::with_capacity(560);
        let mut transcript_seq = 1u64;
        for t_idx in 1..=40u64 {
            let turn_id = format!("bench-turn-{t_idx:03}");
            let m1_id = format!("bench-msg-{t_idx:03}-a");
            let m2_id = format!("bench-msg-{t_idx:03}-b");
            let (m1, _) = append_message_tx(
                tx,
                &make_message(
                    "agent-a",
                    &m1_id,
                    &format!("operator prompt {t_idx} {}", "p".repeat(512)),
                ),
            )?;
            let (m2, _) = append_message_tx(
                tx,
                &make_message(
                    "agent-a",
                    &m2_id,
                    &format!("followup {t_idx} {}", "q".repeat(512)),
                ),
            )?;
            records.push(CanonicalInputEvidence::Message(m1));
            records.push(CanonicalInputEvidence::Message(m2));

            let mut tool_ids = Vec::with_capacity(4);
            for k in 0..4usize {
                let tool_id = format!("bench-tool-{t_idx:03}-{k}");
                let tool = make_tool("agent-a", &tool_id, Some(&turn_id), t_idx, 32 * 1024);
                insert_tool_evidence_tx(tx, &tool)?;
                tool_ids.push(tool_id);
                records.push(CanonicalInputEvidence::ToolExecution(tool));
            }

            let brief_id = format!("bench-brief-{t_idx:03}");
            let brief = make_brief(
                "agent-a",
                &brief_id,
                &turn_id,
                &format!("summary {t_idx} {}", "s".repeat(256)),
            );
            insert_brief_evidence_tx(tx, &brief)?;
            records.push(CanonicalInputEvidence::Brief(brief));

            for j in 0..6usize {
                let tr_id = format!("bench-tr-{t_idx:03}-{j}");
                let (tr, _) = append_transcript_entry_tx(
                    tx,
                    &make_transcript(
                        "agent-a",
                        &tr_id,
                        Some(&turn_id),
                        transcript_seq,
                        &"t".repeat(1800),
                    ),
                )?;
                transcript_seq += 1;
                records.push(CanonicalInputEvidence::Transcript(tr));
            }

            let mut turn = TurnRecord::new("agent-a", &turn_id, t_idx);
            turn.owner = Some(TurnOwner::AgentLifecycle {
                agent_id: "agent-a".into(),
            });
            turn.input_message_ids = vec![m1_id, m2_id];
            turn.tool_execution_ids = tool_ids;
            turn.produced_brief_ids = vec![brief_id];
            turn.terminal = Some(TurnTerminalSummary {
                kind: TurnTerminalKind::Completed,
                completed_at: fixture_time() + chrono::Duration::seconds(t_idx as i64),
                reason: None,
                no_brief_reason: None,
                duration_ms: 0,
            });
            upsert_turn_record_tx(tx, &turn)?;
            let stored_turn = ContextDurableRead::new(tx, "agent-a")
                .turn_by_id(&turn_id)?
                .context("bench turn")?;
            records.push(CanonicalInputEvidence::Turn(stored_turn));
        }
        register_committed_input_evidence_tx(tx, &sc, &records)?;
        Ok(())
    })?;

    let base_request = InputEvidenceLoadRequest {
        query: None,
        selected_completion_brief_ids: Default::default(),
        interrupted_sources: Default::default(),
        windows: vec![
            InputWindowRequest {
                selector: InputWindowSelector::GlobalTurns,
                limit: 40,
            },
            InputWindowRequest {
                selector: InputWindowSelector::RecentTranscript,
                limit: 240,
            },
            InputWindowRequest {
                selector: InputWindowSelector::RecentTools,
                limit: 160,
            },
        ],
        mandatory_roots: Default::default(),
        record_limit: 2048,
        byte_limit: 32 * 1024 * 1024,
    };

    let passes = 10usize;

    // A. Uncached baseline (`max_bytes = 0`): 10 OwnerChange passes.
    db.configure_evidence_cache_for_tests(0, 0);
    let decode_before_uncached = stage_count("db.input.prepare.op.decode");
    let hash_before_uncached = stage_count("db.input.prepare.op.hash");
    let t0 = Instant::now();
    let mut uncached_last = None;
    for _ in 0..passes {
        uncached_last = Some(prepare_via_reader(&db, "agent-a", &base_request)?);
    }
    let uncached_elapsed = t0.elapsed();
    let uncached_decodes = stage_count("db.input.prepare.op.decode") - decode_before_uncached;
    let uncached_hashes = stage_count("db.input.prepare.op.hash") - hash_before_uncached;

    // B. Phase 1 VersionedEvidenceCache enabled: 1 cold pass + 9 warm OwnerChange passes.
    db.configure_evidence_cache_for_tests(64 * 1024 * 1024, 1024 * 1024);
    let decode_before_cached = stage_count("db.input.prepare.op.decode");
    let hash_before_cached = stage_count("db.input.prepare.op.hash");
    let t1_cold = Instant::now();
    let _ = prepare_via_reader(&db, "agent-a", &base_request)?;
    let cold_pass_elapsed = t1_cold.elapsed();
    let t1_warm = Instant::now();
    let mut cached_last = None;
    for _ in 1..passes {
        cached_last = Some(prepare_via_reader(&db, "agent-a", &base_request)?);
    }
    let warm_passes_elapsed = t1_warm.elapsed();
    let cached_elapsed = cold_pass_elapsed + warm_passes_elapsed;
    let cached_decodes = stage_count("db.input.prepare.op.decode") - decode_before_cached;
    let cached_hashes = stage_count("db.input.prepare.op.hash") - hash_before_cached;
    let stats = db.evidence_cache().stats();

    assert_captured_equal(
        uncached_last.as_ref().unwrap(),
        cached_last.as_ref().unwrap(),
    );
    assert_eq!(stats.misses, 560, "only the first cold pass should miss");
    assert_eq!(
        stats.hits,
        560 * (passes as u64 - 1),
        "all 9 subsequent OwnerChange passes must hit 100% in VersionedEvidenceCache"
    );
    assert!(
        cached_decodes * 5 <= uncached_decodes,
        "expected >=5x reduction in canonical JSON decodes: uncached={uncached_decodes}, cached={cached_decodes}"
    );
    assert!(
        cached_hashes * 5 <= uncached_hashes,
        "expected >=5x reduction in SHA-256 payload hashes: uncached={uncached_hashes}, cached={cached_hashes}"
    );

    eprintln!(
        "[phase1-benchmark] 560 records x {passes} OwnerChange passes: \
         uncached_total={:.2}ms ({:.2}ms/pass, decodes={uncached_decodes}, hashes={uncached_hashes}) vs \
         cached_total={:.2}ms (cold_pass={:.2}ms, warm_avg={:.2}ms/pass, decodes={cached_decodes}, hashes={cached_hashes}, hits={}, misses={}, resident_bytes={})",
        uncached_elapsed.as_secs_f64() * 1000.0,
        uncached_elapsed.as_secs_f64() * 1000.0 / (passes as f64),
        cached_elapsed.as_secs_f64() * 1000.0,
        cold_pass_elapsed.as_secs_f64() * 1000.0,
        warm_passes_elapsed.as_secs_f64() * 1000.0 / ((passes - 1) as f64),
        stats.hits,
        stats.misses,
        stats.resident_bytes,
    );
    Ok(())
}

/// Regression test for review finding B1:
/// A reader thread checks out a preparation reader, opens its SQLite `Deferred`
/// transaction, and executes its first `SELECT` (`ContextDurableRead::scope_read`),
/// pinning the connection's WAL read-mark to the pre-deletion snapshot `S_old`.
/// While that reader holds `S_old` before reaching `prefetch_family_batch_cached_tx`,
/// a concurrent writer commits `delete_turn_content` (or `agent_deletions().begin`)
/// and runs post-commit cache eviction. When the reader resumes on `S_old`, its
/// MVCC read succeeds cleanly, and its cache backfill MUST be rejected by the
/// pre-transaction `read_gen` fence (`R_gen < R_snapshot < W_commit < W_evict`).
#[test]
fn phase1_pre_snapshot_read_gen_prevents_stale_backfill_across_interleaved_turn_and_agent_deletion(
) -> Result<()> {
    let (_dir, db) = open_seeded_db()?;
    let sc = scope("agent-a");
    let old_time = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).single().unwrap();

    db.transaction(|tx| {
        for (idx, ts) in [(1u64, old_time), (2u64, fixture_time())] {
            let msg_id = format!("msg-b1-{idx}");
            let tr_id = format!("tr-b1-{idx}");
            let tool_id = format!("tool-b1-{idx}");
            let brief_id = format!("brief-b1-{idx}");
            let turn_id = format!("turn-b1-{idx}");

            let mut msg = make_message("agent-a", &msg_id, &format!("sensitive msg {idx}"));
            msg.created_at = ts;
            let (m, _) = append_message_tx(tx, &msg)?;

            let mut tr = make_transcript(
                "agent-a",
                &tr_id,
                Some(&turn_id),
                idx,
                &format!("sensitive transcript {idx}"),
            );
            tr.created_at = ts;
            let (tr, _) = append_transcript_entry_tx(tx, &tr)?;

            let mut tool = make_tool("agent-a", &tool_id, Some(&turn_id), idx, 512);
            tool.created_at = ts;
            tool.completed_at = Some(ts);
            insert_tool_evidence_tx(tx, &tool)?;

            let mut brief = make_brief("agent-a", &brief_id, &turn_id, &format!("brief {idx}"));
            brief.created_at = ts;
            insert_brief_evidence_tx(tx, &brief)?;

            let mut turn = TurnRecord::new("agent-a", &turn_id, idx);
            turn.created_at = ts;
            turn.owner = Some(TurnOwner::AgentLifecycle {
                agent_id: "agent-a".into(),
            });
            turn.input_message_ids = vec![msg_id];
            turn.tool_execution_ids = vec![tool_id];
            turn.produced_brief_ids = vec![brief_id];
            turn.terminal = Some(TurnTerminalSummary {
                kind: TurnTerminalKind::Completed,
                completed_at: ts,
                reason: None,
                no_brief_reason: None,
                duration_ms: 0,
            });
            upsert_turn_record_tx(tx, &turn)?;
            let stored_turn = ContextDurableRead::new(tx, "agent-a")
                .turn_by_id(&turn_id)?
                .context("stored turn")?;

            register_committed_input_evidence_tx(
                tx,
                &sc,
                &[
                    CanonicalInputEvidence::Message(m),
                    CanonicalInputEvidence::Transcript(tr),
                    CanonicalInputEvidence::ToolExecution(tool),
                    CanonicalInputEvidence::Brief(brief),
                    CanonicalInputEvidence::Turn(stored_turn),
                ],
            )?;
        }
        Ok(())
    })?;

    let request = InputEvidenceLoadRequest {
        query: None,
        selected_completion_brief_ids: Default::default(),
        interrupted_sources: Default::default(),
        windows: vec![
            InputWindowRequest {
                selector: InputWindowSelector::GlobalTurns,
                limit: 8,
            },
            InputWindowRequest {
                selector: InputWindowSelector::RecentTranscript,
                limit: 16,
            },
            InputWindowRequest {
                selector: InputWindowSelector::RecentTools,
                limit: 16,
            },
            InputWindowRequest {
                selector: InputWindowSelector::RecentBriefs,
                limit: 16,
            },
        ],
        mandatory_roots: Default::default(),
        record_limit: 128,
        byte_limit: 1024 * 1024,
    };

    // 1. Interleave cold reader's pre-deletion WAL snapshot with `delete_turn_content("turn-b1-2")`.
    assert!(!db.evidence_cache().contains_any_for_agent("agent-a"));
    let stale_before = db.evidence_cache().stats().stale_drops;
    let (pinned_tx, pinned_rx) = std::sync::mpsc::channel();
    let (deleted_tx, deleted_rx) = std::sync::mpsc::channel();
    let reader_db = db.clone();
    let reader_sc = sc.clone();
    let reader_req = request.clone();
    let reader_handle = std::thread::spawn(move || -> Result<CapturedInputEvidence> {
        let snapshot = reader_db.read_for_preparation_labelled("test.b1_turn_delete", |tx| {
            // First SELECT inside `Deferred` tx pins the pre-deletion WAL snapshot `S_old`.
            let read = ContextDurableRead::new(tx, "agent-a").scope_read()?;
            pinned_tx.send(()).expect("notify pinned");
            deleted_rx
                .recv_timeout(std::time::Duration::from_secs(10))
                .expect("wait for concurrent deletion commit");
            load_input_evidence_with_scope_read_for_source_tx(
                tx,
                &reader_sc,
                reader_req.borrowed(),
                ScopeLiveness::ActiveOnly,
                read,
                Some(InputPreparationSource::OwnerChange),
            )
        })?;
        let InputEvidenceBootstrapSnapshot::Current(current) = snapshot else {
            anyhow::bail!("expected current snapshot on pre-deletion WAL view");
        };
        current.resident.capture()
    });

    pinned_rx
        .recv_timeout(std::time::Duration::from_secs(10))
        .expect("reader must pin pre-deletion WAL snapshot");
    let deletion = delete_turn_content(&db, "agent-a", "turn-b1-2", None, fixture_time())?
        .expect("turn deletion must commit");
    assert!(!deletion.already_deleted);
    deleted_tx.send(()).expect("resume pre-deletion reader");

    let old_view = reader_handle
        .join()
        .expect("reader thread should not panic")?;
    assert_eq!(
        old_view.records.len(),
        10,
        "in-flight MVCC reader still sees all 10 records from its pinned S_old snapshot"
    );
    assert!(
        !db.evidence_cache().contains_any_for_agent("agent-a"),
        "pre-deletion WAL snapshot must NOT backfill deleted/pre-redaction records into VersionedEvidenceCache"
    );
    assert!(
        db.evidence_cache().stats().stale_drops >= stale_before + 10,
        "all 10 stale miss-backfill attempts from S_old must be dropped by pre-snapshot read_gen fence"
    );

    // A fresh post-deletion reader now caches surviving `turn-b1-1` (5 records) and never caches deleted `turn-b1-2` children.
    let post_del = prepare_via_reader(&db, "agent-a", &request)?;
    assert_eq!(post_del.records.len(), 5);
    assert!(db
        .evidence_cache()
        .contains_any_for_record("agent-a", Family::Message, "msg-b1-1"));
    assert!(!db
        .evidence_cache()
        .contains_any_for_record("agent-a", Family::Message, "msg-b1-2"));
    assert!(!db
        .evidence_cache()
        .contains_any_for_record("agent-a", Family::Turn, "turn-b1-2"));

    // 2. Clear cache, then interleave a cold reader's WAL snapshot with `agent_deletions().begin`.
    db.evidence_cache().clear_all();
    assert!(!db.evidence_cache().contains_any_for_agent("agent-a"));
    let stale_before_agent_del = db.evidence_cache().stats().stale_drops;
    let (pinned2_tx, pinned2_rx) = std::sync::mpsc::channel();
    let (deleted2_tx, deleted2_rx) = std::sync::mpsc::channel();
    let reader2_db = db.clone();
    let reader2_sc = sc.clone();
    let reader2_req = request.clone();
    let reader2_handle = std::thread::spawn(move || -> Result<CapturedInputEvidence> {
        let snapshot = reader2_db.read_for_preparation_labelled("test.b1_agent_delete", |tx| {
            let read = ContextDurableRead::new(tx, "agent-a").scope_read()?;
            pinned2_tx.send(()).expect("notify pinned");
            deleted2_rx
                .recv_timeout(std::time::Duration::from_secs(10))
                .expect("wait for agent deletion begin");
            load_input_evidence_with_scope_read_for_source_tx(
                tx,
                &reader2_sc,
                reader2_req.borrowed(),
                ScopeLiveness::ActiveOnly,
                read,
                Some(InputPreparationSource::OwnerChange),
            )
        })?;
        let InputEvidenceBootstrapSnapshot::Current(current) = snapshot else {
            anyhow::bail!("expected current snapshot on pre-deletion WAL view");
        };
        current.resident.capture()
    });

    pinned2_rx
        .recv_timeout(std::time::Duration::from_secs(10))
        .expect("reader2 must pin pre-deletion WAL snapshot");
    let current_rev = db
        .agent_identities()
        .latest("agent-a")?
        .context("agent-a identity")?
        .revision;
    let _ = db
        .agent_deletions()
        .begin("agent-a", current_rev, "operator", false)?;
    deleted2_tx.send(()).expect("resume reader2");

    let old_view2 = reader2_handle
        .join()
        .expect("reader2 thread should not panic")?;
    assert_eq!(old_view2.records.len(), 5);
    assert!(
        !db.evidence_cache().contains_any_for_agent("agent-a"),
        "pre-deletion WAL snapshot must NOT backfill agent-a records after agent deletion begins"
    );
    assert!(db.evidence_cache().stats().stale_drops >= stale_before_agent_del + 5);
    Ok(())
}

/// Regression test for review finding B1 (retention interleaving + autocommit guard):
/// 1. Interleaves an already-pinned pre-prune WAL reader snapshot with online scoped
///    retention pruning (`commit_retention_pass_in_scopes`) and verifies pruned
///    `Transcript`/`ToolExecution` rows are rejected from cache backfill while
///    unpruned rows in the same snapshot can still populate normally.
/// 2. Verifies `enter_active_cache_before_tx` structurally refuses to activate
///    caching if called on a connection that already has an open transaction
///    (`!connection.is_autocommit()`).
#[test]
fn phase1_pre_snapshot_read_gen_prevents_stale_backfill_across_interleaved_retention_and_non_autocommit_guard(
) -> Result<()> {
    let (dir, db) = open_seeded_db()?;
    let sc = scope("agent-a");
    let old_time = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).single().unwrap();

    db.transaction(|tx| {
        let mut tr_expired =
            make_transcript("agent-a", "tr-b1-expired", None, 1, "expired transcript");
        tr_expired.created_at = old_time;
        let (tr_expired, _) = append_transcript_entry_tx(tx, &tr_expired)?;

        let mut tr_live = make_transcript("agent-a", "tr-b1-live", None, 2, "surviving transcript");
        tr_live.created_at = fixture_time();
        let (tr_live, _) = append_transcript_entry_tx(tx, &tr_live)?;

        let mut tool_expired = make_tool("agent-a", "tool-b1-expired", None, 1, 512);
        tool_expired.created_at = old_time;
        tool_expired.completed_at = Some(old_time);
        insert_tool_evidence_tx(tx, &tool_expired)?;

        let mut tool_live = make_tool("agent-a", "tool-b1-live", None, 2, 512);
        tool_live.created_at = fixture_time();
        tool_live.completed_at = Some(fixture_time());
        insert_tool_evidence_tx(tx, &tool_live)?;

        register_committed_input_evidence_tx(
            tx,
            &sc,
            &[
                CanonicalInputEvidence::Transcript(tr_expired),
                CanonicalInputEvidence::Transcript(tr_live),
                CanonicalInputEvidence::ToolExecution(tool_expired),
                CanonicalInputEvidence::ToolExecution(tool_live),
            ],
        )?;
        Ok(())
    })?;

    let request = InputEvidenceLoadRequest {
        query: None,
        selected_completion_brief_ids: Default::default(),
        interrupted_sources: Default::default(),
        windows: vec![
            InputWindowRequest {
                selector: InputWindowSelector::RecentTranscript,
                limit: 16,
            },
            InputWindowRequest {
                selector: InputWindowSelector::RecentTools,
                limit: 16,
            },
        ],
        mandatory_roots: Default::default(),
        record_limit: 128,
        byte_limit: 1024 * 1024,
    };

    let (pinned_tx, pinned_rx) = std::sync::mpsc::channel();
    let (pruned_tx, pruned_rx) = std::sync::mpsc::channel();
    let reader_db = db.clone();
    let reader_sc = sc.clone();
    let reader_req = request.clone();
    let reader_handle = std::thread::spawn(move || -> Result<CapturedInputEvidence> {
        let snapshot = reader_db.read_for_preparation_labelled("test.b1_retention", |tx| {
            let read = ContextDurableRead::new(tx, "agent-a").scope_read()?;
            pinned_tx.send(()).expect("notify pinned");
            pruned_rx
                .recv_timeout(std::time::Duration::from_secs(10))
                .expect("wait for retention commit");
            load_input_evidence_with_scope_read_for_source_tx(
                tx,
                &reader_sc,
                reader_req.borrowed(),
                ScopeLiveness::ActiveOnly,
                read,
                Some(InputPreparationSource::OwnerChange),
            )
        })?;
        let InputEvidenceBootstrapSnapshot::Current(current) = snapshot else {
            anyhow::bail!("expected current snapshot");
        };
        current.resident.capture()
    });

    pinned_rx
        .recv_timeout(std::time::Duration::from_secs(10))
        .expect("reader must pin pre-prune WAL snapshot");
    let mut policy = RuntimeDbRetentionPolicy::default();
    policy.enabled = true;
    policy.transcript_entries_days = 7;
    policy.tool_executions_days = 7;
    policy.transcript_entries_min_rows = 1;
    policy.tool_executions_min_rows = 1;
    let retention = db.commit_retention_pass_in_scopes(policy, fixture_time(), &[sc.clone()])?;
    assert_eq!(
        retention.committed.report.transcript_entries.deleted_rows,
        1
    );
    assert_eq!(retention.committed.report.tool_executions.deleted_rows, 1);
    pruned_tx.send(()).expect("resume pre-prune reader");

    let old_view = reader_handle
        .join()
        .expect("reader thread should not panic")?;
    assert_eq!(old_view.records.len(), 4);
    assert!(
        !db.evidence_cache().contains_any_for_record(
            "agent-a",
            Family::Transcript,
            "tr-b1-expired"
        ),
        "pruned transcript from S_old must be rejected by per-record tombstone_gen > read_gen"
    );
    assert!(
        !db.evidence_cache().contains_any_for_record(
            "agent-a",
            Family::ToolExecution,
            "tool-b1-expired"
        ),
        "pruned tool from S_old must be rejected by per-record tombstone_gen > read_gen"
    );
    assert!(
        db.evidence_cache()
            .contains_any_for_record("agent-a", Family::Transcript, "tr-b1-live")
            && db.evidence_cache().contains_any_for_record(
                "agent-a",
                Family::ToolExecution,
                "tool-b1-live"
            ),
        "unpruned live records in the same snapshot remain eligible for caching"
    );

    // 2. Structural autocommit guard: entering cache AFTER `BEGIN` (`!is_autocommit()`)
    // refuses activation so post-snapshot `read_gen` capture is impossible.
    let mut raw_conn = rusqlite::Connection::open(dir.path().join("runtime.sqlite"))?;
    raw_conn.pragma_update(None, "query_only", true)?;
    let tx = raw_conn.transaction_with_behavior(rusqlite::TransactionBehavior::Deferred)?;
    assert!(!tx.is_autocommit());
    let _guard = super::enter_active_cache_before_tx(db.evidence_cache(), &tx);
    assert!(
        super::active_cache_for_query_only_tx(&tx).is_none(),
        "enter_active_cache_before_tx must reject connections that already opened a transaction"
    );
    Ok(())
}
