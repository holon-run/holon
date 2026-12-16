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
        TurnRecord, TurnTerminalKind, TurnTerminalSummary,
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
fn default_policy_is_enabled_and_prunes_receipts_models_sources_and_terminal_queues() -> Result<()>
{
    assert!(RuntimeDbRetentionPolicy::default().enabled);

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
