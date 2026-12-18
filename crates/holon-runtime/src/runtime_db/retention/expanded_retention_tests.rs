use anyhow::Result;
use chrono::{Duration, Utc};
use rusqlite::params;

use super::*;
use crate::{
    runtime::resident_input_evidence::InputEvidenceScope,
    runtime_db::{
        conversation::bump_source_revision_tx, evidence::upsert_agent_identity_tx,
        repositories::upsert_turn_record_tx,
    },
    types::{
        AgentIdentityRecord, AgentKind, AgentOwnership, AgentProfilePreset, AgentVisibility,
        AuthorityClass, ToolExecutionRecord, ToolExecutionStatus, ToolResultData, ToolResultRef,
        TranscriptEntry, TranscriptEntryKind, TurnRecord, TurnTerminalKind, TurnTerminalSummary,
    },
};
use holon_domain::conversation::{DetailCoverage, DetailCoverageReason};

fn test_db() -> Result<(tempfile::TempDir, RuntimeDb)> {
    let dir = tempfile::tempdir()?;
    let db = RuntimeDb::open_and_migrate(
        dir.path().join("state/runtime.sqlite"),
        dir.path().join("state/runtime.lock"),
    )?;
    let identity = AgentIdentityRecord::new(
        "agent-a",
        AgentKind::Named,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    db.transaction(|tx| upsert_agent_identity_tx(tx, &identity))?;
    Ok((dir, db))
}

fn aggressive_policy() -> RuntimeDbRetentionPolicy {
    RuntimeDbRetentionPolicy {
        enabled: true,
        audit_events_days: 30,
        transcript_entries_days: 30,
        tool_executions_days: 30,
        audit_events_min_rows_per_scope: holon_domain::MAX_EVENT_STREAM_WINDOW,
        transcript_entries_min_rows: 1,
        tool_executions_min_rows: 1,
        usage_attempts_days: 30,
        usage_attempts_min_rows: 1,
        interval_hours: 6,
        incremental_vacuum_pages: 64,
    }
}

#[test]
fn default_policy_is_opt_in_and_explicit_enablement_prunes_operational_tables() -> Result<()> {
    assert!(!RuntimeDbRetentionPolicy::default().enabled);

    let (_dir, db) = test_db()?;
    let now = Utc::now();
    let old_ts = timestamp(now - Duration::days(60));
    let recent_ts = timestamp(now - Duration::days(1));

    // Seed an old completed turn outside the 64-turn strong-root tail by adding
    // 65 newer completed turns for agent-a.
    db.transaction(|tx| {
        let mut old_turn = TurnRecord::new("agent-a", "turn-old", 1);
        old_turn.created_at = now - Duration::days(60);
        old_turn.terminal = Some(TurnTerminalSummary {
            kind: TurnTerminalKind::Interrupted,
            reason: None,
            no_brief_reason: None,
            completed_at: now - Duration::days(60),
            duration_ms: 10,
        });
        upsert_turn_record_tx(tx, &old_turn)?;
        for idx in 0..65_u64 {
            let mut recent = TurnRecord::new("agent-a", format!("turn-recent-{idx}"), idx + 2);
            recent.created_at = now - Duration::minutes(idx as i64);
            recent.terminal = Some(TurnTerminalSummary {
                kind: TurnTerminalKind::Interrupted,
                reason: None,
                no_brief_reason: None,
                completed_at: now - Duration::minutes(idx as i64),
                duration_ms: 5,
            });
            upsert_turn_record_tx(tx, &recent)?;
        }

        // 1. Seed `input_mutation_receipts` (`floor + 4` rows) + 1 matching auto-command
        // + 1 task_stop_effects-protected receipt.
        let floor = holon_domain::MAX_EVENT_STREAM_WINDOW;
        let scopes_a = r#"[{"agent_id":"agent-a","identity_incarnation":1}]"#;
        let digest = "a".repeat(64);
        for idx in 0..(floor + 4) {
            let nonce = format!("receipt-old-{idx:04}");
            tx.execute(
                "INSERT INTO input_mutation_receipts(
                   command_nonce, family, phase_version, command_digest, scope_digest,
                   scopes_json, prepared_at, prepared_json, outcome_json, committed_at, result_digest
                 ) VALUES (?1, 'audit', 1, ?2, ?2, ?3, ?4, '{}', '{}', ?4, ?2)",
                params![nonce, digest, scopes_a, old_ts],
            )?;
        }
        tx.execute(
            "INSERT INTO dispatch_memory_auto_commands(
               command_nonce, base_command_digest, final_command_digest, metadata_digest, payload_json
             ) VALUES ('receipt-old-0000', ?1, ?1, ?1, ?2)",
            params![
                digest,
                r#"{"base":{"scopes":[{"agent_id":"agent-a","identity_incarnation":1}]},"final_descriptor":{"scopes":[{"agent_id":"agent-a","identity_incarnation":1}]}}"#
            ],
        )?;
        tx.execute(
            "INSERT INTO task_stop_effects(
               command_nonce, agent_id, identity_incarnation, task_id, task_created_at,
               generation_digest, intent_digest, prepared_json, intent_json, ack_task_json,
               ack_task_digest, revision, physical_state, child_state, worktree_state,
               result_state, progress_json, created_at, updated_at
             ) VALUES (
               'receipt-old-0001', 'agent-a', 1, 'task-stop-1', ?1,
               ?2, ?2, '{}', '{}', '{}',
               ?2, 1, 'monitor_joined', 'not_required', 'not_required',
               'completed', '{}', ?1, ?1
             )",
            params![old_ts, digest],
        )?;

        // 2. Seed 2 old `model_requests` + 1 recent `model_requests`.
        for (id, turn_id, ts) in [
            ("mr-old-1", "turn-old", old_ts.as_str()),
            ("mr-old-2", "turn-old", old_ts.as_str()),
            ("mr-recent", "turn-recent-0", recent_ts.as_str()),
        ] {
            tx.execute(
                "INSERT INTO model_requests(
                   evidence_id, agent_id, turn_id, created_at, kind, content_hash, payload_json
                 ) VALUES (?1, 'agent-a', ?2, ?3, 'chat', 'hash', '{}')",
                params![id, turn_id, ts],
            )?;
        }

        // 3. Seed 3 missing-canonical `conversation_source_revisions` for `turn-old`
        // (1 witness must survive; redundant rows must prune) + 1 backed recent row.
        for (id, seq) in [("gone-tool-1", 1_i64), ("gone-tool-2", 2_i64), ("gone-tool-3", 3_i64)] {
            bump_source_revision_tx(
                tx,
                "tool",
                id,
                "agent-a",
                Some("turn-old"),
                now - Duration::days(60) + Duration::seconds(seq),
            )?;
        }
        bump_source_revision_tx(
            tx,
            "model_request",
            "mr-recent",
            "agent-a",
            Some("turn-recent-0"),
            now - Duration::days(1),
        )?;

        // 4. Seed `queue_entries` (`floor + 4` rows): old `processed` rows, plus old
        // `interjected` and `quarantined` rows that must never be pruned.
        for idx in 0..(floor + 2) {
            tx.execute(
                "INSERT INTO queue_entries(
                   message_id, agent_id, priority, status, created_at, updated_at,
                   payload_json, identity_incarnation, current_read_revision
                 ) VALUES (?1, 'agent-a', 'normal', 'processed', ?2, ?2, '{}', 1, ?3)",
                params![format!("m-proc-{idx:04}"), old_ts, (idx + 1) as i64],
            )?;
        }
        for (idx, status) in [(0, "interjected"), (1, "quarantined")] {
            tx.execute(
                "INSERT INTO queue_entries(
                   message_id, agent_id, priority, status, created_at, updated_at,
                   payload_json, identity_incarnation, current_read_revision
                 ) VALUES (?1, 'agent-a', 'normal', ?2, ?3, ?3, '{}', 1, ?4)",
                params![
                    format!("m-keep-{status}"),
                    status,
                    old_ts,
                    (floor as i64 + 100 + idx)
                ],
            )?;
        }
        Ok(())
    })?;

    let report = db.run_retention_pass(aggressive_policy(), now)?;

    assert_eq!(report.input_mutation_receipts.protected_rows, 1);
    assert_eq!(
        report
            .input_mutation_receipts
            .protection_reasons
            .get("task_stop_effect"),
        Some(&1)
    );
    assert_eq!(report.input_mutation_receipts.deleted_rows, 4);
    assert_eq!(report.model_requests.deleted_rows, 2);
    assert_eq!(
        report
            .conversation_source_revisions
            .protection_reasons
            .get("retention_gap_witness"),
        Some(&1)
    );
    assert_eq!(report.conversation_source_revisions.deleted_rows, 2);
    assert_eq!(report.queue_entries.deleted_rows, 4);

    let summary = db.conversation().summary_page("agent-a", 100, None, None)?;
    let old_turn_summary = summary
        .turns
        .into_iter()
        .find(|turn| turn.turn_id == "turn-old")
        .expect("turn-old summary");
    assert_eq!(
        old_turn_summary.detail_coverage,
        DetailCoverage::Partial {
            reason: DetailCoverageReason::RetentionGap
        }
    );

    db.with_read(|conn| {
        let auto_left: i64 = conn.query_row(
            "SELECT COUNT(*) FROM dispatch_memory_auto_commands WHERE command_nonce = 'receipt-old-0000'",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(auto_left, 0);
        let stop_receipt_left: i64 = conn.query_row(
            "SELECT COUNT(*) FROM input_mutation_receipts WHERE command_nonce = 'receipt-old-0001'",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(stop_receipt_left, 1);

        let kept_statuses: i64 = conn.query_row(
            "SELECT COUNT(*) FROM queue_entries WHERE status IN ('interjected', 'quarantined')",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(kept_statuses, 2);
        let queue_tombstones: i64 = conn.query_row(
            "SELECT COUNT(*) FROM current_read_prune_tombstones WHERE agent_id = 'agent-a' AND family = 'queue'",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(queue_tombstones, 4);
        Ok(())
    })?;
    let rev = db.read_for_preparation(|tx| {
        crate::runtime_db::current_read_writes::current_revision(
            tx,
            &InputEvidenceScope {
                agent_id: "agent-a".into(),
                identity_incarnation: 1,
            },
        )
    })?;
    assert!(rev >= holon_domain::MAX_EVENT_STREAM_WINDOW as i64 + 101);
    Ok(())
}

#[test]
fn large_backlog_batches_early_stop_advance_cursors_and_preserve_indexed_tool_result_roots(
) -> Result<()> {
    let (_dir, db) = test_db()?;
    let identity_b = AgentIdentityRecord::new(
        "agent-b",
        AgentKind::Named,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    db.transaction(|tx| upsert_agent_identity_tx(tx, &identity_b))?;

    let now = Utc::now();
    let old = now - Duration::days(60);
    let old_ts = timestamp(old);
    let recent = now - Duration::days(1);
    let floor = holon_domain::MAX_EVENT_STREAM_WINDOW;

    db.transaction(|tx| {
        // Seed old completed turns outside the 64-turn tail plus 65 recent completed turns.
        for (turn_id, idx) in [("turn-old-same", 1_u64), ("turn-old-turnless", 2_u64)] {
            let mut t = TurnRecord::new("agent-a", turn_id, idx);
            t.created_at = old;
            t.terminal = Some(TurnTerminalSummary {
                kind: TurnTerminalKind::Interrupted,
                reason: None,
                no_brief_reason: None,
                completed_at: old + Duration::seconds(30),
                duration_ms: 30_000,
            });
            upsert_turn_record_tx(tx, &t)?;
        }
        for idx in 0..65_u64 {
            let mut t = TurnRecord::new("agent-a", format!("turn-tail-{idx}"), idx + 10);
            t.created_at = now - Duration::minutes(idx as i64);
            t.terminal = Some(TurnTerminalSummary {
                kind: TurnTerminalKind::Interrupted,
                reason: None,
                no_brief_reason: None,
                completed_at: now - Duration::minutes(idx as i64),
                duration_ms: 5,
            });
            upsert_turn_record_tx(tx, &t)?;
        }

        // Seed >2048 recent turnless transcript rows for agent-a so ToolResultsRootLookup
        // bypasses both global_exact and per-agent small exact caches and exercises
        // indexed turn + turn-windowed lookups.
        for idx in 0..2100_u32 {
            let mut entry = TranscriptEntry::new(
                "agent-a",
                TranscriptEntryKind::IncomingMessage,
                None,
                None,
                serde_json::json!({"text": idx}),
            );
            entry.id = format!("tr-recent-fill-{idx:04}");
            entry.created_at = recent;
            super::super::evidence::upsert_transcript_entry_tx(tx, &entry)?;
        }

        // Seed 1,250 expired transcript entries to verify batch early-stop.
        for idx in 0..1250_u32 {
            let mut entry = TranscriptEntry::new(
                "agent-a",
                TranscriptEntryKind::IncomingMessage,
                None,
                None,
                serde_json::json!({"old": idx}),
            );
            entry.id = format!("tr-old-{idx:04}");
            entry.created_at = old - Duration::seconds(2000 - idx as i64);
            super::super::evidence::upsert_transcript_entry_tx(tx, &entry)?;
        }

        // Surviving same-turn ToolResults entry (recent) referencing old tool `tool-ref-same-turn`.
        let mut same_turn_tr = TranscriptEntry::new(
            "agent-a",
            TranscriptEntryKind::ToolResults,
            Some(1),
            None,
            serde_json::to_value(ToolResultData::RefsWithWrapper {
                turn_id: Some("turn-old-same".into()),
                refs: vec![ToolResultRef {
                    tool_call_id: "call-1".into(),
                    tool_execution_id: Some("tool-ref-same-turn".into()),
                    provider_visible_text: Some("ok".into()),
                    content_truncated: false,
                    is_error: false,
                }],
            })?,
        );
        same_turn_tr.id = "tr-keep-same-turn".into();
        same_turn_tr.created_at = recent;
        super::super::evidence::upsert_transcript_entry_tx(tx, &same_turn_tr)?;

        // Surviving legacy turnless ToolResults entry (`turn_id: None`, timestamp inside turn
        // window but still inside retention window when transcript_entries_days > tool_executions_days).
        let mut turnless_tr = TranscriptEntry::new(
            "agent-a",
            TranscriptEntryKind::ToolResults,
            Some(1),
            None,
            serde_json::to_value(ToolResultData::RefsWithWrapper {
                turn_id: None,
                refs: vec![ToolResultRef {
                    tool_call_id: "call-2".into(),
                    tool_execution_id: Some("tool-ref-turnless".into()),
                    provider_visible_text: Some("ok".into()),
                    content_truncated: false,
                    is_error: false,
                }],
            })?,
        );
        turnless_tr.id = "tr-keep-turnless".into();
        turnless_tr.created_at = old + Duration::seconds(5);
        super::super::evidence::upsert_transcript_entry_tx(tx, &turnless_tr)?;

        // Seed the 2 referenced old tools + 1,200 unreferenced old tools + 1 recent tool.
        let mk_tool = |id: String, turn_id: Option<&str>, ts| ToolExecutionRecord {
            id: id.clone(),
            agent_id: "agent-a".into(),
            work_item_id: None,
            turn_index: 1,
            turn_id: turn_id.map(str::to_owned),
            tool_name: "test_tool".into(),
            created_at: ts,
            completed_at: Some(ts),
            duration_ms: 1,
            authority_class: AuthorityClass::RuntimeInstruction,
            status: ToolExecutionStatus::Success,
            input: serde_json::json!({}),
            output: serde_json::json!({"ok": true}),
            summary: id,
            call_binding: None,
            invocation_surface: None,
        };
        super::super::evidence::insert_tool_evidence_tx(
            tx,
            &mk_tool("tool-ref-same-turn".into(), Some("turn-old-same"), old),
        )?;
        super::super::evidence::insert_tool_evidence_tx(
            tx,
            &mk_tool("tool-ref-turnless".into(), Some("turn-old-turnless"), old),
        )?;
        for idx in 0..1200_u32 {
            super::super::evidence::insert_tool_evidence_tx(
                tx,
                &mk_tool(
                    format!("tool-old-{idx:04}"),
                    Some("turn-old-same"),
                    old - Duration::seconds(2000 - idx as i64),
                ),
            )?;
        }
        super::super::evidence::insert_tool_evidence_tx(
            tx,
            &mk_tool("tool-recent".into(), None, recent),
        )?;

        // Seed audit_events across 2 scopes (floor + 700 expired each = 1,400 expired total).
        for agent in ["agent-a", "agent-b"] {
            let total = (floor + 700) as i64;
            for seq in 1..=total {
                tx.execute(
                    "INSERT INTO audit_events(
                       audit_event_id, event_seq, agent_id, kind, created_at, data_json
                     ) VALUES (?1, ?2, ?3, 'test', ?4, '{}')",
                    params![format!("aud-{agent}-{seq}"), seq, agent, old_ts],
                )?;
            }
            tx.execute(
                "INSERT INTO runtime_sequences(domain, scope_key, last_value)
                 VALUES ('audit_event', ?1, ?2)",
                params![format!("agent:{agent}"), total],
            )?;
        }

        // Seed input_mutation_receipts: 5 protected head rows + (floor + 1,250) expired rows.
        let scopes_a = r#"[{"agent_id":"agent-a","identity_incarnation":1}]"#;
        let digest = "b".repeat(64);
        for idx in 0..5_u32 {
            let nonce = format!("rcpt-prot-{idx}");
            tx.execute(
                "INSERT INTO input_mutation_receipts(
                   command_nonce, family, phase_version, command_digest, scope_digest,
                   scopes_json, prepared_at, prepared_json, outcome_json, committed_at, result_digest
                 ) VALUES (?1, 'audit', 1, ?2, ?2, ?3, ?4, '{}', '{}', ?4, ?2)",
                params![nonce, digest, scopes_a, old_ts],
            )?;
            tx.execute(
                "INSERT INTO task_stop_effects(
                   command_nonce, agent_id, identity_incarnation, task_id, task_created_at,
                   generation_digest, intent_digest, prepared_json, intent_json, ack_task_json,
                   ack_task_digest, revision, physical_state, child_state, worktree_state,
                   result_state, progress_json, created_at, updated_at
                 ) VALUES (
                   ?1, 'agent-a', 1, ?2, ?3,
                   ?4, ?4, '{}', '{}', '{}',
                   ?4, 1, 'monitor_joined', 'not_required', 'not_required',
                   'completed', '{}', ?3, ?3
                 )",
                params![nonce, format!("stop-task-{idx}"), old_ts, digest],
            )?;
        }
        for idx in 0..(floor + 1250) {
            let nonce = format!("rcpt-exp-{idx:05}");
            tx.execute(
                "INSERT INTO input_mutation_receipts(
                   command_nonce, family, phase_version, command_digest, scope_digest,
                   scopes_json, prepared_at, prepared_json, outcome_json, committed_at, result_digest
                 ) VALUES (?1, 'audit', 1, ?2, ?2, ?3, ?4, '{}', '{}', ?4, ?2)",
                params![nonce, digest, scopes_a, old_ts],
            )?;
        }
        Ok(())
    })?;

    // Keep transcript_entries_days = 90 (> 60d) while tool_executions_days = 30 so
    // `tr-keep-turnless` (60d old) survives in `transcript_entries` and must protect
    // `tool-ref-turnless` via the >2048 turn-windowed lookup!
    let mut policy = aggressive_policy();
    policy.transcript_entries_days = 60; // old (exact 60d) is not < cutoff, while old - 1..2000s IS < cutoff!

    // Exercise scoped reservation + commit across passes to verify cursor consistency.
    let scopes_1 = db.retention_input_scopes(policy.clone(), now)?;
    let pass_1 = db
        .commit_retention_pass_in_scopes(policy.clone(), now, &scopes_1)?
        .committed
        .report;
    assert_eq!(
        pass_1.audit_events.deleted_rows,
        RETENTION_DELETE_BATCH_ROWS as u64
    );
    assert_eq!(
        pass_1.transcript_entries.deleted_rows,
        RETENTION_DELETE_BATCH_ROWS as u64
    );
    assert_eq!(
        pass_1.tool_executions.deleted_rows,
        RETENTION_DELETE_BATCH_ROWS as u64
    );
    assert_eq!(
        pass_1.input_mutation_receipts.deleted_rows,
        RETENTION_DELETE_BATCH_ROWS as u64
    );
    assert!(pass_1.has_more_backlog());

    // Drain remaining backlog in bounded passes.
    let mut final_report = pass_1;
    for _ in 0..5 {
        let scopes = db.retention_input_scopes(policy.clone(), now)?;
        final_report = db
            .commit_retention_pass_in_scopes(policy.clone(), now, &scopes)?
            .committed
            .report;
        if !final_report.has_more_backlog() {
            break;
        }
    }
    assert!(!final_report.has_more_backlog());

    // Both RefsWithWrapper-referenced old tool executions must survive!
    assert!(db
        .evidence()
        .tool_execution_by_id("agent-a", "tool-ref-same-turn")?
        .is_some());
    assert!(db
        .evidence()
        .tool_execution_by_id("agent-a", "tool-ref-turnless")?
        .is_some());
    assert!(db
        .evidence()
        .tool_execution_by_id("agent-a", "tool-old-0000")?
        .is_none());
    assert!(db
        .evidence()
        .tool_execution_by_id("agent-a", "tool-old-1199")?
        .is_none());

    db.with_read(|conn| {
        for agent in ["agent-a", "agent-b"] {
            let left: usize = conn.query_row(
                "SELECT COUNT(*) FROM audit_events WHERE agent_id = ?1",
                [agent],
                |r| r.get(0),
            )?;
            assert_eq!(left, floor);
        }
        let receipts_left: usize =
            conn.query_row("SELECT COUNT(*) FROM input_mutation_receipts", [], |r| {
                r.get(0)
            })?;
        // Exactly the floor rows remain (including the 5 protected head rows).
        assert_eq!(receipts_left, floor);
        let protected_left: usize = conn.query_row(
            "SELECT COUNT(*) FROM input_mutation_receipts WHERE command_nonce LIKE 'rcpt-prot-%'",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(protected_left, 5);
        Ok(())
    })?;
    Ok(())
}

#[test]
fn retention_cursors_do_not_advance_when_inner_or_outer_transaction_rolls_back() -> Result<()> {
    let (_dir, db) = test_db()?;
    let now = Utc::now();
    let old = now - Duration::days(60);
    let old_ts = timestamp(old);
    let recent = now - Duration::days(1);
    let floor = holon_domain::MAX_EVENT_STREAM_WINDOW;

    db.transaction(|tx| {
        for idx in 0..1250_u32 {
            let mut entry = TranscriptEntry::new(
                "agent-a",
                TranscriptEntryKind::IncomingMessage,
                None,
                None,
                serde_json::json!({"seq": idx}),
            );
            entry.id = format!("tr-rb-{idx:04}");
            entry.created_at = old - Duration::seconds(2000 - idx as i64);
            super::super::evidence::upsert_transcript_entry_tx(tx, &entry)?;
        }
        let mut keep = TranscriptEntry::new(
            "agent-a",
            TranscriptEntryKind::IncomingMessage,
            None,
            None,
            serde_json::json!({"keep": true}),
        );
        keep.id = "tr-rb-recent".into();
        keep.created_at = recent;
        super::super::evidence::upsert_transcript_entry_tx(tx, &keep)?;

        let scopes_a = r#"[{"agent_id":"agent-a","identity_incarnation":1}]"#;
        let digest = "c".repeat(64);
        for idx in 0..(floor + 1250) {
            let nonce = format!("rcpt-rb-{idx:05}");
            tx.execute(
                "INSERT INTO input_mutation_receipts(
                   command_nonce, family, phase_version, command_digest, scope_digest,
                   scopes_json, prepared_at, prepared_json, outcome_json, committed_at, result_digest
                 ) VALUES (?1, 'audit', 1, ?2, ?2, ?3, ?4, '{}', '{}', ?4, ?2)",
                params![nonce, digest, scopes_a, old_ts],
            )?;
        }
        for idx in 0..(floor + 2) {
            tx.execute(
                "INSERT INTO queue_entries(
                   message_id, agent_id, priority, status, created_at, updated_at,
                   payload_json, identity_incarnation, current_read_revision
                 ) VALUES (?1, 'agent-a', 'normal', 'processed', ?2, ?2, '{}', 1, ?3)",
                params![format!("q-rb-{idx:04}"), old_ts, (idx + 1) as i64],
            )?;
        }
        Ok(())
    })?;

    let policy = aggressive_policy();
    let scopes = db.retention_input_scopes(policy.clone(), now)?;

    // 1. Force a failure at the tail of `commit_retention_pass_in_scopes` (after
    // `transcript_cursor` and `receipts_rowid` have already been computed).
    db.connection()?.execute_batch(
        "CREATE TRIGGER abort_retention_queue_delete
         BEFORE DELETE ON queue_entries
         BEGIN
           SELECT RAISE(ABORT, 'simulated late transaction failure');
         END;",
    )?;
    assert!(db
        .commit_retention_pass_in_scopes(policy.clone(), now, &scopes)
        .is_err());
    assert_eq!(
        db.retention_cursors.lock().unwrap().clone(),
        RetentionScanCursors::default()
    );
    db.connection()?
        .execute_batch("DROP TRIGGER abort_retention_queue_delete;")?;

    // 2. Simulate an outer transaction (like `PreparedExternalInputEvidence::Retention`)
    // where `commit_retention_pass_in_scopes_tx` succeeds (`Ok(scoped)`), but a later
    // outer step fails and rolls back the transaction before `tx.commit()`.
    {
        let mut conn = db.connection()?;
        let tx = conn.transaction()?;
        let scoped = db.commit_retention_pass_in_scopes_tx(&tx, &policy, now, &scopes)?;
        assert!(scoped.next_cursors.transcript_cursor.is_some());
        assert!(scoped.next_cursors.receipts_rowid > 0);
        // Drop `tx` without committing to roll back.
    }
    assert_eq!(
        db.retention_cursors.lock().unwrap().clone(),
        RetentionScanCursors::default()
    );

    // 3. The next committed pass must still start from the beginning and delete
    // the exact first 1,000 rows rather than skipping `tr-rb-0000..0999`.
    let committed = db
        .commit_retention_pass_in_scopes(policy, now, &scopes)?
        .committed;
    assert_eq!(
        committed.report.transcript_entries.deleted_rows,
        RETENTION_DELETE_BATCH_ROWS as u64
    );
    assert_eq!(
        committed.report.input_mutation_receipts.deleted_rows,
        RETENTION_DELETE_BATCH_ROWS as u64
    );
    assert!(db
        .transcript_entries()
        .by_id(Some("agent-a"), "tr-rb-0000")?
        .is_none());
    assert!(db
        .transcript_entries()
        .by_id(Some("agent-a"), "tr-rb-0999")?
        .is_none());
    assert!(db
        .transcript_entries()
        .by_id(Some("agent-a"), "tr-rb-1000")?
        .is_some());
    Ok(())
}

#[test]
fn exact_tool_result_ref_index_protects_out_of_window_cross_agent_and_backfilled_refs() -> Result<()>
{
    let (_dir, db) = test_db()?;
    let identity_b = AgentIdentityRecord::new(
        "agent-b",
        AgentKind::Named,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    db.transaction(|tx| upsert_agent_identity_tx(tx, &identity_b))?;

    let now = chrono::DateTime::parse_from_rfc3339("2026-06-15T12:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    let old = now - Duration::days(60);
    let recent = now - Duration::days(1);
    let hour_early = chrono::DateTime::parse_from_rfc3339("2026-03-15T01:02:00Z")
        .unwrap()
        .with_timezone(&Utc);
    let hour_late = chrono::DateTime::parse_from_rfc3339("2026-03-15T01:48:00Z")
        .unwrap()
        .with_timezone(&Utc);
    let hour_late_ref_ts = chrono::DateTime::parse_from_rfc3339("2026-03-16T01:40:00Z")
        .unwrap()
        .with_timezone(&Utc);

    db.transaction(|tx| {
        // Seed > 4,000 transcript entries (> RETENTION_TOOL_REF_BACKFILL_BATCH_ROWS
        // and > old 2,048 threshold).
        for idx in 0..4200_u32 {
            let mut entry = TranscriptEntry::new(
                "agent-a",
                TranscriptEntryKind::IncomingMessage,
                None,
                None,
                serde_json::json!({"fill": idx}),
            );
            entry.id = format!("tr-fill-{idx:04}");
            entry.created_at = recent - Duration::seconds(idx as i64);
            super::super::evidence::upsert_transcript_entry_tx(tx, &entry)?;
        }

        // 1. Out-of-window turnless `tool_results` (59 days newer than tool).
        let mut tr_oow = TranscriptEntry::new(
            "agent-a",
            TranscriptEntryKind::ToolResults,
            Some(1),
            None,
            serde_json::to_value(ToolResultData::RefsWithWrapper {
                turn_id: None,
                refs: vec![ToolResultRef {
                    tool_call_id: "call-oow".into(),
                    tool_execution_id: Some("tool-out-of-window".into()),
                    provider_visible_text: Some("ok".into()),
                    content_truncated: false,
                    is_error: false,
                }],
            })?,
        );
        tr_oow.id = "tr-out-of-window".into();
        tr_oow.created_at = recent;
        super::super::evidence::upsert_transcript_entry_tx(tx, &tr_oow)?;

        // 2. Cross-agent turnless `tool_results` (`agent-b` referencing `agent-a`'s tool).
        let mut tr_cross = TranscriptEntry::new(
            "agent-b",
            TranscriptEntryKind::ToolResults,
            Some(1),
            None,
            serde_json::to_value(ToolResultData::RefsWithWrapper {
                turn_id: None,
                refs: vec![ToolResultRef {
                    tool_call_id: "call-cross".into(),
                    tool_execution_id: Some("tool-cross-agent".into()),
                    provider_visible_text: Some("ok".into()),
                    content_truncated: false,
                    is_error: false,
                }],
            })?,
        );
        tr_cross.id = "tr-cross-agent".into();
        tr_cross.created_at = recent;
        super::super::evidence::upsert_transcript_entry_tx(tx, &tr_cross)?;

        // 3. Same-hour different-minute turnless candidate (`01:48:00Z` referenced at `+1d - 8m`,
        // preceded in the same UTC hour by unreferenced `01:02:00Z`).
        let mut tr_hour_late = TranscriptEntry::new(
            "agent-a",
            TranscriptEntryKind::ToolResults,
            Some(1),
            None,
            serde_json::to_value(ToolResultData::RefsWithWrapper {
                turn_id: None,
                refs: vec![ToolResultRef {
                    tool_call_id: "call-hour-late".into(),
                    tool_execution_id: Some("tool-hour-late".into()),
                    provider_visible_text: Some("ok".into()),
                    content_truncated: false,
                    is_error: false,
                }],
            })?,
        );
        tr_hour_late.id = "tr-hour-late".into();
        tr_hour_late.created_at = hour_late_ref_ts;
        super::super::evidence::upsert_transcript_entry_tx(tx, &tr_hour_late)?;

        let mk_tool = |id: &str, ts| ToolExecutionRecord {
            id: id.into(),
            agent_id: "agent-a".into(),
            work_item_id: None,
            turn_index: 1,
            turn_id: None,
            tool_name: "test_tool".into(),
            created_at: ts,
            completed_at: Some(ts),
            duration_ms: 1,
            authority_class: AuthorityClass::RuntimeInstruction,
            status: ToolExecutionStatus::Success,
            input: serde_json::json!({}),
            output: serde_json::json!({"ok": true}),
            summary: id.into(),
            call_binding: None,
            invocation_surface: None,
        };
        for (id, ts) in [
            ("tool-hour-early", hour_early),
            ("tool-hour-late", hour_late),
            ("tool-out-of-window", old),
            ("tool-cross-agent", old + Duration::seconds(1)),
            ("tool-unreferenced", old + Duration::seconds(2)),
            ("tool-recent-keep", recent),
        ] {
            super::super::evidence::insert_tool_evidence_tx(tx, &mk_tool(id, ts))?;
        }

        // Simulate a pre-`v144` database upgraded via `v144` O(log N) DDL before any
        // retention pass has backfilled `transcript_tool_result_refs`.
        tx.execute("DELETE FROM transcript_tool_result_refs", [])?;
        tx.execute(
            "UPDATE transcript_tool_result_refs_backfill
             SET cursor_created_at = '',
                 cursor_evidence_id = '',
                 upper_created_at = COALESCE((SELECT MAX(created_at) FROM transcript_entries), ''),
                 completed = 0
             WHERE singleton = 1",
            [],
        )?;
        Ok(())
    })?;

    // Keep all transcript entries inside their retention window (`365d`) while pruning
    // tool executions older than `30d`.
    let mut policy = aggressive_policy();
    policy.transcript_entries_days = 365;
    policy.tool_executions_days = 30;

    // `dry_run` (`plan_retention`) must be exact even before online backfill runs.
    let dry = db.plan_retention(policy.clone(), now)?;
    assert_eq!(dry.tool_executions.protected_rows, 3);
    assert_eq!(dry.tool_executions.planned_delete_rows, 2);

    // Online Pass 1: > 4,000 unbackfilled rows -> backfills first 4,000 rows and defers
    // `tool_executions` deletion until exact index is complete.
    let scopes_1 = db.retention_input_scopes(policy.clone(), now)?;
    assert!(scopes_1.is_empty());
    let pass_1 = db
        .commit_retention_pass_in_scopes(policy.clone(), now, &scopes_1)?
        .committed
        .report;
    assert!(pass_1.tool_ref_backfill_advanced);
    assert!(pass_1.tool_ref_backfill_remaining);
    assert!(pass_1.made_progress());
    assert!(pass_1.has_more_backlog());
    assert_eq!(pass_1.tool_executions.deleted_rows, 0);

    // Online Pass 2: finishes remaining ~203 rows (`completed = 1`) and prunes the 2
    // unreferenced expired tools while protecting all 3 referenced tools.
    let scopes_2 = db.retention_input_scopes(policy.clone(), now)?;
    let pass_2 = db
        .commit_retention_pass_in_scopes(policy.clone(), now, &scopes_2)?
        .committed
        .report;
    assert!(pass_2.tool_ref_backfill_advanced);
    assert!(!pass_2.tool_ref_backfill_remaining);
    assert!(!pass_2.has_more_backlog());
    assert_eq!(pass_2.tool_executions.protected_rows, 3);
    assert_eq!(pass_2.tool_executions.deleted_rows, 2);

    for protected_id in ["tool-out-of-window", "tool-cross-agent", "tool-hour-late"] {
        assert!(
            db.evidence()
                .tool_execution_by_id("agent-a", protected_id)?
                .is_some(),
            "{protected_id} must remain protected"
        );
    }
    for deleted_id in ["tool-hour-early", "tool-unreferenced"] {
        assert!(
            db.evidence()
                .tool_execution_by_id("agent-a", deleted_id)?
                .is_none(),
            "{deleted_id} must be pruned"
        );
    }

    // Deleting `tr-out-of-window` must trigger `transcript_tool_result_refs_delete` so the
    // next retention pass reclaims `tool-out-of-window`.
    db.transaction(|tx| {
        tx.execute(
            "DELETE FROM transcript_entries WHERE evidence_id = 'tr-out-of-window'",
            [],
        )?;
        Ok(())
    })?;
    let scopes_3 = db.retention_input_scopes(policy.clone(), now)?;
    let pass_3 = db
        .commit_retention_pass_in_scopes(policy, now, &scopes_3)?
        .committed
        .report;
    assert_eq!(pass_3.tool_executions.deleted_rows, 1);
    assert!(db
        .evidence()
        .tool_execution_by_id("agent-a", "tool-out-of-window")?
        .is_none());
    assert!(db
        .evidence()
        .tool_execution_by_id("agent-a", "tool-cross-agent")?
        .is_some());
    assert!(db
        .evidence()
        .tool_execution_by_id("agent-a", "tool-hour-late")?
        .is_some());
    Ok(())
}

#[test]
fn rowid_cursors_advance_past_newer_prefix_when_timestamps_diverge_from_rowid_order() -> Result<()>
{
    let (_dir, db) = test_db()?;
    let now = Utc::now();
    let recent_ts = timestamp(now - Duration::minutes(1));
    let old_ts = timestamp(now - Duration::days(60));

    db.transaction(|tx| {
        let scopes_a = r#"[{"agent_id":"agent-a","identity_incarnation":1}]"#;
        let digest = "d".repeat(64);
        // 4,005 newer rows at rowid 1..=4005, followed by 2 expired rows at rowid 4006..=4007
        // (simulating clock rollback, backfill, or out-of-order import).
        for idx in 0..4005_u32 {
            tx.execute(
                "INSERT INTO input_mutation_receipts(
                   command_nonce, family, phase_version, command_digest, scope_digest,
                   scopes_json, prepared_at, prepared_json, outcome_json, committed_at, result_digest
                 ) VALUES (?1, 'audit', 1, ?2, ?2, ?3, ?4, '{}', '{}', ?4, ?2)",
                params![format!("rcpt-new-{idx:04}"), digest, scopes_a, recent_ts],
            )?;
            tx.execute(
                "INSERT INTO model_requests(
                   evidence_id, agent_id, turn_id, created_at, kind, content_hash, payload_json
                 ) VALUES (?1, 'agent-a', NULL, ?2, 'chat', 'hash', '{}')",
                params![format!("mr-new-{idx:04}"), recent_ts],
            )?;
        }
        for idx in 0..2_u32 {
            tx.execute(
                "INSERT INTO input_mutation_receipts(
                   command_nonce, family, phase_version, command_digest, scope_digest,
                   scopes_json, prepared_at, prepared_json, outcome_json, committed_at, result_digest
                 ) VALUES (?1, 'audit', 1, ?2, ?2, ?3, ?4, '{}', '{}', ?4, ?2)",
                params![format!("rcpt-late-old-{idx}"), digest, scopes_a, old_ts],
            )?;
            tx.execute(
                "INSERT INTO model_requests(
                   evidence_id, agent_id, turn_id, created_at, kind, content_hash, payload_json
                 ) VALUES (?1, 'agent-a', NULL, ?2, 'chat', 'hash', '{}')",
                params![format!("mr-late-old-{idx}"), old_ts],
            )?;
        }
        Ok(())
    })?;

    let policy = aggressive_policy();

    // Pass 1 scans rowid 1..=4000 (all newer than cutoff) and must advance both rowid
    // cursors to 4000 rather than resetting early to 0.
    let pass_1 = db.run_retention_pass(policy.clone(), now)?;
    assert_eq!(pass_1.input_mutation_receipts.deleted_rows, 0);
    assert!(pass_1.input_mutation_receipts.scan_truncated);
    assert_eq!(pass_1.model_requests.deleted_rows, 0);
    assert!(pass_1.model_requests.scan_truncated);
    {
        let cursors = db.retention_cursors.lock().unwrap();
        assert_eq!(cursors.receipts_rowid, RETENTION_SCAN_BUDGET_ROWS as i64);
        assert_eq!(
            cursors.model_requests_rowid,
            RETENTION_SCAN_BUDGET_ROWS as i64
        );
    }

    // Pass 2 resumes from rowid > 4000, reaches rowid 4006..=4007, deletes both expired
    // rows in each table, and wraps both cursors back to 0 at physical table end.
    let pass_2 = db.run_retention_pass(policy, now)?;
    assert_eq!(pass_2.input_mutation_receipts.deleted_rows, 2);
    assert_eq!(pass_2.model_requests.deleted_rows, 2);
    {
        let cursors = db.retention_cursors.lock().unwrap();
        assert_eq!(cursors.receipts_rowid, 0);
        assert_eq!(cursors.model_requests_rowid, 0);
    }
    Ok(())
}

#[test]
fn brief_linkage_survives_partial_and_full_audit_prefix_pruning_and_new_atomic_writes() -> Result<()>
{
    let (dir, db) = test_db()?;
    let db_path = dir.path().join("state/runtime.sqlite");
    let lock_path = dir.path().join("state/runtime.lock");
    let now = Utc::now();
    let old = now - Duration::days(60);

    // 1. Create linked Briefs atomically with old timestamps so retention can prune them.
    let mut old_briefs = Vec::new();
    for idx in 0..3_usize {
        let mut brief = BriefRecord::new(
            "agent-a",
            crate::types::BriefKind::Result,
            format!("old brief {idx}"),
            None,
            None,
        );
        brief.created_at = old + Duration::seconds(idx as i64);
        let event = crate::types::brief_created_event_for(&brief)?;
        let commit =
            db.evidence()
                .append_brief_with_created_event(Some("agent-a"), &brief, &event, &[])?;
        assert!(commit.event_inserted);
        assert_eq!(commit.brief.created_event_seq, Some(commit.event.event_seq));
        old_briefs.push((commit.brief.id, commit.event.event_seq));
    }

    // 2. Append enough newer audit events to exceed `audit_events_min_rows_per_scope`,
    //    then run real retention to perform partial prefix pruning covering old `brief_created` rows.
    let floor = holon_domain::MAX_EVENT_STREAM_WINDOW;
    for idx in 0..floor {
        let mut event =
            crate::types::AuditEvent::legacy("agent_heartbeat", serde_json::json!({ "idx": idx }));
        event.created_at = now - Duration::minutes(5) + Duration::milliseconds(idx as i64);
        db.audit_events().append(Some("agent-a"), &event)?;
    }

    let report = db.run_retention_pass(aggressive_policy(), now)?;
    assert_eq!(report.audit_events.deleted_rows, old_briefs.len() as u64);

    let window_after_partial = db.agent_event_recovery_window(Some("agent-a"))?;
    let expected_partial_watermark = old_briefs.last().unwrap().1 + 1;
    assert_eq!(
        window_after_partial.oldest_retained_seq,
        expected_partial_watermark
    );
    // Original `briefs.created_event_seq` references are preserved untouched.
    for (brief_id, expected_seq) in &old_briefs {
        let stored = db
            .evidence()
            .brief_by_id("agent-a", brief_id)?
            .expect("brief preserved across retention");
        assert_eq!(stored.created_event_seq, Some(*expected_seq));
    }
    drop(db);

    // Reopen runs startup verification and confirms linkage remains verified.
    let db = RuntimeDb::open_and_migrate(&db_path, &lock_path)?;
    assert!(
        db.observer_sync_foundations()?
            .brief_atomic_linkage_verified
    );
    {
        let connection = db.connection()?;
        let detail: String = connection.query_row(
            "SELECT detail FROM observer_sync_capability_verifications WHERE capability = ?1",
            [holon_storage::observer_sync::BRIEF_ATOMIC_LINKAGE_VERIFIED],
            |row| row.get(0),
        )?;
        let detail: serde_json::Value = serde_json::from_str(&detail)?;
        assert_eq!(detail["verified"], true);
        assert_eq!(detail["pruned_exempt_linkages"], old_briefs.len() as u64);
        assert_eq!(detail["unmatched_linkages"], 0);
        assert_eq!(detail["shared_sequences"], 0);
    }

    // Publishing a new Brief after partial pruning still commits atomically.
    let mid_brief = BriefRecord::new(
        "agent-a",
        crate::types::BriefKind::Result,
        "mid brief after partial retention",
        None,
        None,
    );
    let mid_event = crate::types::brief_created_event_for(&mid_brief)?;
    let mid_commit = db.evidence().append_brief_with_created_event(
        Some("agent-a"),
        &mid_brief,
        &mid_event,
        &[],
    )?;
    assert!(mid_commit.event_inserted);
    assert_eq!(
        mid_commit.brief.created_event_seq,
        Some(mid_commit.event.event_seq)
    );
    assert!(mid_commit.event.event_seq >= window_after_partial.oldest_retained_seq);

    // 3. Perform full prefix pruning via `delete_audit_prefix` so 0 events survive
    //    and watermark advances to `head + 1`.
    let head_before_full = db
        .agent_event_recovery_window(Some("agent-a"))?
        .event_head_seq;
    let first_retained_after_full = i64::try_from(head_before_full + 1)?;
    let deleted_full = db.transaction(|tx| {
        delete_audit_prefix(tx, Some("agent-a"), first_retained_after_full, u64::MAX)
    })?;
    assert!(deleted_full > 0);
    {
        let connection = db.connection()?;
        let remaining: i64 = connection.query_row(
            "SELECT COUNT(*) FROM audit_events WHERE agent_id = 'agent-a'",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(remaining, 0);
    }
    let window_after_full = db.agent_event_recovery_window(Some("agent-a"))?;
    assert_eq!(window_after_full.event_head_seq, head_before_full);
    assert_eq!(window_after_full.oldest_retained_seq, head_before_full + 1);
    for (brief_id, expected_seq) in old_briefs.iter().chain(std::iter::once(&(
        mid_commit.brief.id.clone(),
        mid_commit.event.event_seq,
    ))) {
        let stored = db
            .evidence()
            .brief_by_id("agent-a", brief_id)?
            .expect("brief preserved after full prefix pruning");
        assert_eq!(stored.created_event_seq, Some(*expected_seq));
    }
    drop(db);

    // Reopen after full prefix pruning verifies with all 4 old briefs retention-exempt.
    let db = RuntimeDb::open_and_migrate(&db_path, &lock_path)?;
    assert!(
        db.observer_sync_foundations()?
            .brief_atomic_linkage_verified
    );
    {
        let connection = db.connection()?;
        let detail: String = connection.query_row(
            "SELECT detail FROM observer_sync_capability_verifications WHERE capability = ?1",
            [holon_storage::observer_sync::BRIEF_ATOMIC_LINKAGE_VERIFIED],
            |row| row.get(0),
        )?;
        let detail: serde_json::Value = serde_json::from_str(&detail)?;
        assert_eq!(detail["verified"], true);
        assert_eq!(detail["pruned_exempt_linkages"], 4);
        assert_eq!(detail["unmatched_linkages"], 0);
    }

    // 4. Publishing a brand-new Brief after full prefix pruning commits atomically at
    //    `event_seq == head + 1 == oldest_retained_seq` and passes re-verification.
    let post_brief = BriefRecord::new(
        "agent-a",
        crate::types::BriefKind::Result,
        "post full-prune brief",
        None,
        None,
    );
    let post_event = crate::types::brief_created_event_for(&post_brief)?;
    let post_commit = db.evidence().append_brief_with_created_event(
        Some("agent-a"),
        &post_brief,
        &post_event,
        &[],
    )?;
    assert!(post_commit.event_inserted);
    assert_eq!(post_commit.event.event_seq, head_before_full + 1);
    assert_eq!(
        post_commit.brief.created_event_seq,
        Some(head_before_full + 1)
    );
    drop(db);

    let reopened = RuntimeDb::open_and_migrate(&db_path, &lock_path)?;
    assert!(
        reopened
            .observer_sync_foundations()?
            .brief_atomic_linkage_verified
    );
    Ok(())
}

#[test]
fn retention_deletes_tool_rows_without_index_tombstones() -> Result<()> {
    let (_dir, db) = test_db()?;
    let now = Utc::now();
    let old = now - Duration::days(60);
    let mut active_turn = TurnRecord::new("agent-a", "turn-active", 1);
    active_turn.created_at = old;
    db.turn_records().upsert(&active_turn)?;
    for (id, turn_id) in [
        ("tool-protected", Some("turn-active")),
        ("tool-deleted", None),
    ] {
        db.evidence().append_tool_execution(&ToolExecutionRecord {
            id: id.into(),
            agent_id: "agent-a".into(),
            work_item_id: None,
            turn_index: 1,
            turn_id: turn_id.map(ToString::to_string),
            tool_name: "ExecCommand".into(),
            created_at: old,
            completed_at: Some(old),
            duration_ms: 1,
            authority_class: AuthorityClass::RuntimeInstruction,
            status: ToolExecutionStatus::Success,
            input: serde_json::json!({"cmd": "echo retired"}),
            output: serde_json::json!({"exit_code": 0}),
            summary: id.into(),
            call_binding: None,
            invocation_surface: None,
        })?;
    }

    let report = db.run_retention_pass(aggressive_policy(), now)?;
    assert_eq!(report.tool_executions.protected_rows, 1);
    assert_eq!(report.tool_executions.deleted_rows, 1);
    assert!(db
        .evidence()
        .tool_execution_by_id("agent-a", "tool-protected")?
        .is_some());
    assert!(db
        .evidence()
        .tool_execution_by_id("agent-a", "tool-deleted")?
        .is_none());
    // Tool executions are not memory index sources: deleting one writes no
    // index tombstone.
    assert!(db
        .runtime_index_outbox()
        .read_after("agent-a", 0, 10)?
        .is_empty());
    Ok(())
}
