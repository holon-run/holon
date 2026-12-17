use super::*;
use crate::connection::configure_persistent_database;
use chrono::{Duration, SecondsFormat, Utc};
use rusqlite::params;
use std::collections::BTreeSet;

fn digest(ch: char) -> String {
    std::iter::repeat_n(ch, 64).collect()
}

fn setup_v144_connection() -> Result<Connection> {
    let mut connection = Connection::open_in_memory()?;
    configure_persistent_database(&connection)?;
    ensure_migration_table(&connection)?;
    for migration in MIGRATIONS
        .iter()
        .filter(|migration| migration.version < RETIRED_REDUNDANT_RECEIPTS_CLEANUP_VERSION)
    {
        apply_migration(&mut connection, migration, |_, _| Ok(()))?;
    }
    assert_eq!(
        current_schema_version(&connection)?,
        TRANSCRIPT_TOOL_RESULT_REFS_VERSION
    );
    Ok(connection)
}

fn insert_receipt(
    connection: &Connection,
    nonce: &str,
    family: &str,
    scopes_json: &str,
    committed_at: &str,
) -> Result<()> {
    connection.execute(
        "INSERT INTO input_mutation_receipts (
           command_nonce, family, phase_version, command_digest, scope_digest,
           scopes_json, prepared_at, prepared_json, outcome_json, committed_at, result_digest
         ) VALUES (?1, ?2, 1, ?3, ?4, ?5, ?6, '{}', '{}', ?6, ?7)",
        params![
            nonce,
            family,
            digest('a'),
            digest('b'),
            scopes_json,
            committed_at,
            digest('c'),
        ],
    )?;
    Ok(())
}

fn insert_agent_identity(connection: &Connection, agent_id: &str, status: &str) -> Result<()> {
    let now = Utc::now().to_rfc3339_opts(SecondsFormat::Nanos, true);
    let payload = serde_json::json!({
        "agent_id": agent_id,
        "incarnation": 1,
        "status": status,
    })
    .to_string();
    connection.execute(
        "INSERT INTO agent_identities (
           agent_id, kind, visibility, status, created_at, updated_at, payload_json
         ) VALUES (?1, 'standard', 'primary', ?2, ?3, ?3, ?4)",
        params![agent_id, status, now, payload],
    )?;
    Ok(())
}

fn insert_deletion_job(
    connection: &Connection,
    job_id: &str,
    agent_id: &str,
    status: &str,
) -> Result<()> {
    let now = Utc::now().to_rfc3339_opts(SecondsFormat::Nanos, true);
    connection.execute(
        "INSERT INTO agent_deletion_jobs (
           deletion_id, agent_id, status, phase, created_at, updated_at, payload_json
         ) VALUES (?1, ?2, ?3, 'cleanup', ?4, ?4, '{}')",
        params![job_id, agent_id, status, now],
    )?;
    Ok(())
}

fn insert_task_stop_effect(
    connection: &Connection,
    command_nonce: &str,
    result_nonce: Option<&str>,
    intent_json: &str,
    agent_id: &str,
    task_id: &str,
) -> Result<()> {
    let now = Utc::now().to_rfc3339_opts(SecondsFormat::Nanos, true);
    connection.execute(
        "INSERT INTO task_stop_effects (
           command_nonce, agent_id, identity_incarnation, task_id, task_created_at,
           generation_digest, intent_digest, prepared_json, intent_json, ack_task_json,
           ack_task_digest, revision, physical_state, child_state, worktree_state,
           result_state, result_nonce, progress_json, created_at, updated_at
         ) VALUES (
           ?1, ?2, 1, ?3, ?4, ?5, ?6, '{}', ?7, '{}', ?8, 1,
           'pending', 'not_required', 'not_required', 'pending', ?9, '{}', ?4, ?4
         )",
        params![
            command_nonce,
            agent_id,
            task_id,
            now,
            digest('d'),
            digest('e'),
            intent_json,
            digest('f'),
            result_nonce,
        ],
    )?;
    Ok(())
}

fn remaining_nonces(connection: &Connection) -> Result<BTreeSet<String>> {
    let mut stmt = connection.prepare("SELECT command_nonce FROM input_mutation_receipts")?;
    let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
    let mut nonces = BTreeSet::new();
    for row in rows {
        nonces.insert(row?);
    }
    Ok(nonces)
}

#[test]
fn v145_cleans_retired_redundant_receipts_while_enforcing_all_guards() -> Result<()> {
    let mut connection = setup_v144_connection()?;

    let old_ts = (Utc::now() - Duration::days(3)).to_rfc3339_opts(SecondsFormat::Nanos, true);
    let recent_ts = (Utc::now() - Duration::hours(2)).to_rfc3339_opts(SecondsFormat::Nanos, true);

    insert_agent_identity(&connection, "agent-active", "active")?;
    insert_agent_identity(&connection, "agent-deleting", "deleting")?;
    insert_agent_identity(&connection, "agent-job-pending", "active")?;
    insert_agent_identity(&connection, "agent-job-done", "active")?;
    insert_agent_identity(&connection, "agent-unfinished-dispatch", "active")?;
    insert_agent_identity(&connection, "agent-corrupt-checkpoint", "active")?;
    insert_agent_identity(&connection, "agent-retired-handoff", "active")?;
    insert_agent_identity(&connection, "agent-open-turn", "active")?;
    insert_agent_identity(&connection, "agent-closed-turn", "active")?;
    insert_deletion_job(&connection, "del-pending", "agent-job-pending", "running")?;
    insert_deletion_job(&connection, "del-done", "agent-job-done", "completed")?;

    let active_scope = r#"[{"agent_id":"agent-active","identity_incarnation":1}]"#;
    let deleting_scope = r#"[{"agent_id":"agent-deleting","identity_incarnation":1}]"#;
    let job_pending_scope = r#"[{"agent_id":"agent-job-pending","identity_incarnation":1}]"#;
    let job_done_scope = r#"[{"agent_id":"agent-job-done","identity_incarnation":1}]"#;
    let unfinished_scope = r#"[{"agent_id":"agent-unfinished-dispatch","identity_incarnation":1}]"#;
    let corrupt_cp_scope = r#"[{"agent_id":"agent-corrupt-checkpoint","identity_incarnation":1}]"#;
    let retired_handoff_scope =
        r#"[{"agent_id":"agent-retired-handoff","identity_incarnation":1}]"#;
    let open_turn_scope = r#"[{"agent_id":"agent-open-turn","identity_incarnation":1}]"#;
    let closed_turn_scope = r#"[{"agent_id":"agent-closed-turn","identity_incarnation":1}]"#;
    let multi_scope_with_deleting = r#"[{"agent_id":"agent-active","identity_incarnation":1},{"agent_id":"agent-deleting","identity_incarnation":1}]"#;

    // Eligible for deletion:
    insert_receipt(&connection, "del-audit-old", "audit", active_scope, &old_ts)?;
    insert_receipt(
        &connection,
        "del-audit-recent",
        "audit",
        active_scope,
        &recent_ts,
    )?;
    insert_receipt(
        &connection,
        "del-evidence-old",
        "evidence",
        active_scope,
        &old_ts,
    )?;
    insert_receipt(
        &connection,
        "del-posture-old",
        "agent_posture",
        active_scope,
        &old_ts,
    )?;
    insert_receipt(
        &connection,
        "del-audit-completed-job",
        "audit",
        job_done_scope,
        &old_ts,
    )?;

    // Must be preserved: replay-fencing `audit:operator-provider-entry:*` receipts
    // remain live readers after #5497 even for otherwise idle agents:
    insert_receipt(
        &connection,
        "audit:operator-provider-entry:turn_replay_fence",
        "audit",
        active_scope,
        &old_ts,
    )?;

    // Must be preserved: recent evidence/agent_posture and invalid timestamps:
    insert_receipt(
        &connection,
        "keep-evidence-recent",
        "evidence",
        active_scope,
        &recent_ts,
    )?;
    insert_receipt(
        &connection,
        "keep-posture-recent",
        "agent_posture",
        active_scope,
        &recent_ts,
    )?;
    insert_receipt(
        &connection,
        "keep-evidence-bad-ts",
        "evidence",
        active_scope,
        "not-a-timestamp",
    )?;

    // Must be preserved: control-flow families regardless of age:
    for (nonce, family) in [
        ("keep-task-result", "task_result"),
        ("keep-queue", "queue"),
        ("keep-task", "task"),
        ("keep-work-item", "work_item"),
        ("keep-timer", "timer"),
    ] {
        insert_receipt(&connection, nonce, family, active_scope, &old_ts)?;
    }

    // Must be preserved: protected by task_stop_effects (command_nonce, result_nonce, phase_nonce):
    insert_receipt(&connection, "keep-stop-cmd", "audit", active_scope, &old_ts)?;
    insert_receipt(&connection, "keep-stop-res", "audit", active_scope, &old_ts)?;
    insert_receipt(
        &connection,
        "keep-stop-phase",
        "audit",
        active_scope,
        &old_ts,
    )?;
    insert_task_stop_effect(
        &connection,
        "keep-stop-cmd",
        Some("keep-stop-res"),
        r#"{"result":{"phase_nonce":"keep-stop-phase"}}"#,
        "agent-active",
        "task-1",
    )?;
    // Unrelated malformed intent_json must not break migration evaluation:
    insert_receipt(
        &connection,
        "keep-stop-bad-json",
        "task",
        active_scope,
        &old_ts,
    )?;
    insert_task_stop_effect(
        &connection,
        "keep-stop-bad-json",
        None,
        "{not-valid-json",
        "agent-active",
        "task-2",
    )?;

    // Must be preserved: protected by dispatch_memory_auto_commands:
    insert_receipt(&connection, "keep-auto-cmd", "audit", active_scope, &old_ts)?;
    connection.execute(
        "INSERT INTO dispatch_memory_auto_commands (
           command_nonce, base_command_digest, final_command_digest, metadata_digest, payload_json
         ) VALUES (?1, ?2, ?3, ?4, '{}')",
        params!["keep-auto-cmd", digest('1'), digest('2'), digest('3')],
    )?;

    // Must be preserved: deleting agent or incomplete deletion job:
    insert_receipt(
        &connection,
        "keep-deleting-identity",
        "audit",
        deleting_scope,
        &old_ts,
    )?;
    insert_receipt(
        &connection,
        "keep-deleting-multi-scope",
        "audit",
        multi_scope_with_deleting,
        &old_ts,
    )?;
    insert_receipt(
        &connection,
        "keep-deleting-job",
        "evidence",
        job_pending_scope,
        &old_ts,
    )?;

    // Must be preserved: unfinished dispatch_memory_checkpoints, retired handoffs,
    // and open turns (`terminal_kind IS NULL`) protect ALL families (including audit)
    // matching `retention.rs`:
    connection.execute(
        "INSERT INTO dispatch_memory_checkpoints (
           agent_id, identity_incarnation, turn_id, source_message_id, turn_index,
           state, seed_digest, record_digest, payload_json
         ) VALUES (?1, 1, 'turn-unfinished', 'msg-1', 1, 'pending', ?2, ?3, ?4)",
        params![
            "agent-unfinished-dispatch",
            digest('4'),
            digest('5'),
            r#"{"state":"pending","original_start":{"command_nonce":"keep-unfinished-start"},"obligation":{"members":{"m1":{"original":{"command_nonce":"keep-unfinished-member"}}}}}"#,
        ],
    )?;
    connection.execute(
        "INSERT INTO dispatch_memory_checkpoints (
           agent_id, identity_incarnation, turn_id, source_message_id, turn_index,
           state, seed_digest, record_digest, payload_json
         ) VALUES (?1, 1, 'turn-corrupt', 'msg-2', 1, 'started', ?2, ?3, '{bad-json')",
        params!["agent-corrupt-checkpoint", digest('6'), digest('7')],
    )?;
    connection.execute(
        "INSERT INTO dispatch_memory_retired_handoffs (
           agent_id, identity_incarnation, turn_id, source_message_id, turn_index,
           seed_digest, checkpoint_digest, control_command_id, control_digest,
           run_id, runtime_lease_id, record_digest, payload_json
         ) VALUES (?1, 1, 'turn-retired-handoff', 'msg-3', 1, ?2, ?3, 'cmd-1', ?4, 'run-1', 'lease-1', ?5, '{}')",
        params![
            "agent-retired-handoff",
            digest('8'),
            digest('9'),
            digest('a'),
            digest('b'),
        ],
    )?;
    connection.execute(
        "INSERT INTO turn_records (
           turn_id, turn_index, agent_id, terminal_kind, created_at, completed_at, payload_json
         ) VALUES ('turn-open', 1, 'agent-open-turn', NULL, ?1, NULL, '{}')",
        params![&old_ts],
    )?;
    connection.execute(
        "INSERT INTO turn_records (
           turn_id, turn_index, agent_id, terminal_kind, created_at, completed_at, payload_json
         ) VALUES ('turn-closed', 1, 'agent-closed-turn', 'completed', ?1, ?1, '{}')",
        params![&old_ts],
    )?;
    insert_receipt(
        &connection,
        "keep-unfinished-start",
        "agent_posture",
        unfinished_scope,
        &old_ts,
    )?;
    insert_receipt(
        &connection,
        "keep-unfinished-member",
        "audit",
        unfinished_scope,
        &old_ts,
    )?;
    insert_receipt(
        &connection,
        "keep-unfinished-evidence",
        "evidence",
        unfinished_scope,
        &old_ts,
    )?;
    insert_receipt(
        &connection,
        "keep-unfinished-unrelated-audit",
        "audit",
        unfinished_scope,
        &old_ts,
    )?;
    insert_receipt(
        &connection,
        "keep-corrupt-checkpoint-audit",
        "audit",
        corrupt_cp_scope,
        &old_ts,
    )?;
    insert_receipt(
        &connection,
        "keep-retired-handoff-audit",
        "audit",
        retired_handoff_scope,
        &old_ts,
    )?;
    insert_receipt(
        &connection,
        "keep-retired-handoff-evidence",
        "evidence",
        retired_handoff_scope,
        &old_ts,
    )?;
    insert_receipt(
        &connection,
        "keep-open-turn-audit",
        "audit",
        open_turn_scope,
        &old_ts,
    )?;
    insert_receipt(
        &connection,
        "keep-open-turn-evidence",
        "evidence",
        open_turn_scope,
        &old_ts,
    )?;
    insert_receipt(
        &connection,
        "keep-open-turn-posture",
        "agent_posture",
        open_turn_scope,
        &old_ts,
    )?;
    insert_receipt(
        &connection,
        "del-closed-turn-audit",
        "audit",
        closed_turn_scope,
        &old_ts,
    )?;

    // Must be preserved: malformed / empty / missing-agent_id scopes_json (fail-closed):
    insert_receipt(&connection, "keep-scope-bad-json", "audit", "{bad", &old_ts)?;
    insert_receipt(&connection, "keep-scope-empty", "audit", "[]", &old_ts)?;
    insert_receipt(&connection, "keep-scope-object", "audit", "{}", &old_ts)?;
    insert_receipt(
        &connection,
        "keep-scope-no-agent",
        "audit",
        r#"[{"identity_incarnation":1}]"#,
        &old_ts,
    )?;

    let v145 = MIGRATIONS
        .iter()
        .find(|m| m.version == RETIRED_REDUNDANT_RECEIPTS_CLEANUP_VERSION)
        .expect("v145 migration must exist");
    apply_migration(&mut connection, v145, unexpected_runtime_backfill)?;
    assert_eq!(
        current_schema_version(&connection)?,
        RETIRED_REDUNDANT_RECEIPTS_CLEANUP_VERSION
    );

    let expected_remaining: BTreeSet<String> = [
        "audit:operator-provider-entry:turn_replay_fence",
        "keep-evidence-recent",
        "keep-posture-recent",
        "keep-evidence-bad-ts",
        "keep-task-result",
        "keep-queue",
        "keep-task",
        "keep-work-item",
        "keep-timer",
        "keep-stop-cmd",
        "keep-stop-res",
        "keep-stop-phase",
        "keep-stop-bad-json",
        "keep-auto-cmd",
        "keep-deleting-identity",
        "keep-deleting-multi-scope",
        "keep-deleting-job",
        "keep-unfinished-start",
        "keep-unfinished-member",
        "keep-unfinished-evidence",
        "keep-unfinished-unrelated-audit",
        "keep-corrupt-checkpoint-audit",
        "keep-retired-handoff-audit",
        "keep-retired-handoff-evidence",
        "keep-open-turn-audit",
        "keep-open-turn-evidence",
        "keep-open-turn-posture",
        "keep-scope-bad-json",
        "keep-scope-empty",
        "keep-scope-object",
        "keep-scope-no-agent",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    assert_eq!(remaining_nonces(&connection)?, expected_remaining);

    // Foreign keys must remain completely clean.
    let fk_violations: i64 =
        connection.query_row("SELECT COUNT(*) FROM pragma_foreign_key_check", [], |r| {
            r.get(0)
        })?;
    assert_eq!(fk_violations, 0);

    // Rewinding schema_migrations and re-running v145 must be idempotent.
    connection.execute(
        "DELETE FROM schema_migrations WHERE version = ?1",
        [RETIRED_REDUNDANT_RECEIPTS_CLEANUP_VERSION],
    )?;
    apply_migration(&mut connection, v145, unexpected_runtime_backfill)?;
    assert_eq!(remaining_nonces(&connection)?, expected_remaining);
    Ok(())
}
