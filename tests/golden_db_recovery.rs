//! Golden-DB historical snapshot replay gate (#4716).
//!
//! Each checked-in snapshot under `tests/fixtures/golden_db/` is a
//! desensitized, minimal SQLite database at a historical schema
//! cross-section (see that directory's README.md and manifest.json for
//! provenance and the sanitization checklist). This gate replays the full
//! production path for every snapshot:
//!
//! 1. `RuntimeDb::open_and_migrate` upgrades the snapshot through the real
//!    migration chain to the HEAD schema; `PRAGMA integrity_check` and
//!    `PRAGMA foreign_key_check` must pass.
//! 2. `RuntimeHost::new_with_provider` constructs the host, then the same
//!    durable startup reconciliation the daemon runs converges interrupted
//!    state, and the snapshot's live agents cold-load.
//! 3. Every live agent finishes one Stub provider dispatch round for its
//!    pre-queued input: no quarantined activation, no new runtime_error
//!    audit events, and no WorkItem source-revision inversion remains.
//!
//! Snapshot regeneration is dev-only and never runs in CI; see
//! `tests/fixtures/golden_db/README.md`.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use anyhow::{Context, Result};
use async_trait::async_trait;
use holon::config::AppConfig;
use holon::host::RuntimeHost;
use holon::provider::{AgentProvider, ModelBlock, ProviderTurnRequest, ProviderTurnResponse};
use holon::runtime_db::RuntimeDb;
use holon::runtime_error::describe_runtime_error;
use holon::types::{
    AgentStatus, AuthorityClass, ControlAction, MessageBody, MessageEnvelope, MessageKind,
    MessageOrigin, Priority, QueueEntryStatus,
};
use rusqlite::{params, Connection};
use tempfile::tempdir;
use tokio::time::{sleep, Duration};

/// Must stay in lockstep with the last entry of
/// `crates/holon-storage/src/migrations.rs::MIGRATIONS`; the regeneration
/// test in `crates/holon-runtime/src/host/tests/golden_db_fixture_tests.rs`
/// fails if the fixtures disagree.
const HEAD_SCHEMA_VERSION: i64 = 156;

struct SnapshotCase {
    file: &'static str,
    source_schema_version: i64,
    /// Live agents that must cold-start and complete one dispatch round.
    live_agents: &'static [&'static str],
    /// The pre-queued input each live agent must consume, keyed by agent.
    pending_inputs: &'static [(&'static str, &'static str)],
}

const SNAPSHOTS: &[SnapshotCase] = &[
    SnapshotCase {
        file: "v46_queue_head_era.sqlite",
        source_schema_version: 46,
        live_agents: &["golden-agent-v46"],
        pending_inputs: &[],
    },
    SnapshotCase {
        file: "v95_deep_lineage_era.sqlite",
        source_schema_version: 95,
        live_agents: &["golden-agent-v95"],
        pending_inputs: &[],
    },
    SnapshotCase {
        file: "v123_interrupted_turn_drift.sqlite",
        source_schema_version: 123,
        live_agents: &["golden-agent-v123"],
        pending_inputs: &[("golden-agent-v123", "golden-pending-v123")],
    },
    SnapshotCase {
        file: "v125_pre_canonical_scheduling.sqlite",
        source_schema_version: 125,
        live_agents: &["golden-agent-v123"],
        pending_inputs: &[("golden-agent-v123", "golden-pending-v123")],
    },
];

/// Deterministic stand-in model provider: one text block per turn.
struct GoldenStubProvider {
    calls: AtomicUsize,
}

#[async_trait]
impl AgentProvider for GoldenStubProvider {
    async fn complete_turn(&self, _request: ProviderTurnRequest) -> Result<ProviderTurnResponse> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(ProviderTurnResponse {
            normalized_token_usage: None,
            blocks: vec![ModelBlock::Text {
                text: "golden stub dispatch round".into(),
            }],
            stop_reason: None,
            input_tokens: 8,
            output_tokens: 4,
            cache_usage: None,
            provider_message_id: None,
            provider_request_id: None,
            request_diagnostics: None,
        })
    }
}

fn fixture_path(file: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/golden_db")
        .join(file)
}

fn open_readonly(db_path: &Path) -> Result<Connection> {
    let connection = Connection::open_with_flags(
        db_path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    Ok(connection)
}

fn scalar_i64(connection: &Connection, sql: &str) -> Result<i64> {
    Ok(connection.query_row(sql, [], |row| row.get(0))?)
}

fn foreign_key_violations(connection: &Connection) -> Result<usize> {
    let mut statement = connection.prepare("PRAGMA foreign_key_check")?;
    let violations = statement.query_map([], |_| Ok(()))?.count();
    Ok(violations)
}

fn runtime_error_events(connection: &Connection) -> Result<i64> {
    scalar_i64(
        connection,
        "SELECT COUNT(*) FROM audit_events WHERE kind = 'runtime_error'",
    )
}

/// Verified pre-upgrade backups (#4708) that the cross-version migration
/// must leave beside the migrated database, in deterministic order.
fn upgrade_backup_files(state_dir: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(state_dir)
        .expect("golden-db state dir readable")
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| {
                    name.starts_with("runtime.sqlite.schema-upgrade.") && name.ends_with(".bak")
                })
        })
        .collect();
    files.sort();
    files
}

/// Failure diagnostics: dump the durable state a timed-out dispatch round
/// leaves behind, so a CI gate failure is observable without a local rerun.
fn dump_replay_diagnostics(connection: &Connection, agent_id: &str, message_id: &str) {
    let sections: &[(&str, &str)] = &[
        (
            "queue_entries",
            "SELECT message_id, status, updated_at FROM queue_entries ORDER BY message_id",
        ),
        (
            "agent_states",
            "SELECT agent_id, status, json_extract(payload_json, '$.current_turn_id'), \
             current_work_item_id \
             FROM agent_states",
        ),
        (
            "turn_records",
            "SELECT agent_id, turn_id, turn_index, \
             json_extract(payload_json, '$.terminal.kind') FROM turn_records",
        ),
        (
            "execution_protocol_attempts",
            "SELECT agent_id, attempt_id, json_extract(payload_json, '$.state'), \
             json_extract(payload_json, '$.terminal_outcome_id') \
             FROM execution_protocol_attempts",
        ),
        (
            "work_items",
            "SELECT agent_id, work_item_id, revision, json_extract(payload_json, '$.state') \
             FROM work_items",
        ),
        (
            "execution_protocol_work_items",
            "SELECT agent_id, work_item_id, json_extract(payload_json, '$.source_revision') \
             FROM execution_protocol_work_items",
        ),
        (
            "audit_events_tail",
            "SELECT kind, COALESCE(agent_id, ''), \
             substr(replace(data_json, char(10), ' '), 1, 1200) \
             FROM audit_events ORDER BY rowid DESC LIMIT 40",
        ),
    ];
    eprintln!("=== golden-db replay diagnostics: agent {agent_id} queue {message_id} ===");
    for (label, sql) in sections {
        eprintln!("--- {label} ---");
        let Ok(mut statement) = connection.prepare(sql) else {
            continue;
        };
        let column_count = statement.column_count();
        let rows = statement.query_map([], |row| {
            let mut parts = Vec::new();
            for index in 0..column_count {
                let value = match row.get_ref(index) {
                    Ok(rusqlite::types::ValueRef::Null) => "NULL".to_string(),
                    Ok(rusqlite::types::ValueRef::Integer(value)) => value.to_string(),
                    Ok(rusqlite::types::ValueRef::Text(value)) => {
                        String::from_utf8_lossy(value).to_string()
                    }
                    _ => "?".to_string(),
                };
                parts.push(value);
            }
            Ok(parts.join(" | "))
        });
        if let Ok(rows) = rows {
            for row in rows.flatten() {
                eprintln!("  {row}");
            }
        }
    }
}

/// Open WorkItems whose agent-side registration revision disagrees with the
/// durable row (the #4698 fail-closed shape) must not survive startup
/// recovery's convergence pass.
fn source_revision_inversions(connection: &Connection) -> Result<Vec<(String, String, i64)>> {
    let mut statement = connection.prepare(
        "SELECT w.agent_id, w.work_item_id, w.revision
         FROM work_items w JOIN execution_protocol_work_items e
           ON e.agent_id = w.agent_id AND e.work_item_id = w.work_item_id
         WHERE json_extract(w.payload_json, '$.state') = 'open'
           AND json_extract(e.payload_json, '$.source_revision') != w.revision",
    )?;
    let rows = statement
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

#[tokio::test]
async fn golden_db_snapshots_upgrade_recover_and_dispatch() -> Result<()> {
    for case in SNAPSHOTS {
        let source = fixture_path(case.file);
        assert!(
            source.is_file(),
            "golden-db snapshot missing: {} (regenerate per tests/fixtures/golden_db/README.md)",
            source.display()
        );
        let source_prune_scope = if case.source_schema_version == 125 {
            Some(open_readonly(&source)?.query_row(
                "SELECT identity_incarnation,revision FROM scheduling_domain_records
                 WHERE agent_id='golden-agent-v123' AND family='timer'
                   AND record_id='golden-pruned-timer-v125' AND availability='pruned'",
                [],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
            )?)
        } else {
            None
        };
        let source_pending_queue_scope = if matches!(case.source_schema_version, 123 | 125) {
            Some(open_readonly(&source)?.query_row(
                "SELECT identity_incarnation,revision FROM current_read_qualification
                 WHERE family='queue' AND record_id='golden-pending-v123'
                   AND agent_id='golden-agent-v123'",
                [],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
            )?)
        } else {
            None
        };

        let home = tempdir()?;
        let state_dir = home.path().join("state");
        std::fs::create_dir_all(&state_dir)?;
        let db_path = state_dir.join("runtime.sqlite");
        std::fs::copy(&source, &db_path)?;
        let lock_path = state_dir.join("runtime.lock");

        // Phase 1: full-chain migration through the real migration runner.
        {
            let db = RuntimeDb::open_and_migrate(&db_path, &lock_path)
                .with_context(|| format!("{}: open_and_migrate failed", case.file))?;
            let connection = db.connection()?;
            // The schema authority after migration is the
            // `schema_migrations` ledger: the real migration runner never
            // writes `PRAGMA user_version`, which the checked-in snapshots
            // carry only as the desensitization checklist's cross-section
            // marker.
            let max_applied = scalar_i64(
                &connection,
                "SELECT COALESCE(MAX(version), 0) FROM schema_migrations",
            )?;
            assert_eq!(
                max_applied, HEAD_SCHEMA_VERSION,
                "{}: applied history",
                case.file
            );
            for retired in holon::runtime_db::migrations::RETIRED_SHADOW_QUALIFICATION_VIEWS
                .iter()
                .chain(holon::runtime_db::migrations::RETIRED_SHADOW_QUALIFICATION_TABLES)
                .chain(std::iter::once(&"storage_domains"))
            {
                let exists: bool = connection.query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name=?1)",
                    [retired],
                    |row| row.get(0),
                )?;
                assert!(
                    !exists,
                    "{}: retired table/view {retired} must be physically dropped",
                    case.file
                );
            }
            if let Some((expected_inc, expected_rev)) = source_pending_queue_scope {
                let pending: (i64, i64) = connection.query_row(
                    "SELECT identity_incarnation,current_read_revision
                     FROM queue_entries
                     WHERE message_id='golden-pending-v123'",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )?;
                assert_eq!(
                    pending,
                    (expected_inc, expected_rev),
                    "{}: pending Queue scope",
                    case.file
                );
                assert_eq!(pending.0, 1, "{}: pending Queue scope", case.file);
                assert!(pending.1 > 0, "{}: pending Queue revision", case.file);
                let (healthy, drifted): (Option<i64>, Option<i64>) = connection.query_row(
                    "SELECT
                       (SELECT identity_incarnation FROM audit_events
                        WHERE agent_id='golden-agent-v123' AND kind='scheduler_posture_decision'
                        ORDER BY event_seq LIMIT 1),
                       (SELECT identity_incarnation FROM audit_events
                        WHERE agent_id='golden-agent-v123' AND kind='work_item_plan_artifact_refreshed'
                        ORDER BY event_seq LIMIT 1)",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )?;
                assert_eq!(
                    (healthy, drifted),
                    (Some(1), None),
                    "{}: a healthy and a digest-drifted Event in the same migration",
                    case.file
                );
            }
            if let Some((incarnation, revision)) = source_prune_scope {
                assert_eq!(
                    connection.query_row(
                        "SELECT COUNT(*) FROM scheduling_prune_tombstones t
                         WHERE t.agent_id='golden-agent-v123' AND t.family='timer'
                           AND t.record_id='golden-pruned-timer-v125'
                           AND EXISTS(SELECT 1 FROM agent_identities i WHERE i.agent_id=t.agent_id
                                      AND json_extract(i.payload_json,'$.incarnation')=?1)
                           AND t.prune_revision=?2",
                        params![incarnation, revision],
                        |row| row.get::<_, i64>(0),
                    )?,
                    1,
                    "{}: the Scheduling migration must preserve the v125 scoped prune revision",
                    case.file
                );
            }
            let integrity: String =
                connection.query_row("PRAGMA integrity_check", [], |row| row.get(0))?;
            assert_eq!(integrity, "ok", "{}: PRAGMA integrity_check", case.file);
            assert_eq!(
                foreign_key_violations(&connection)?,
                0,
                "{}: PRAGMA foreign_key_check",
                case.file
            );
            assert_eq!(
                runtime_error_events(&connection)?,
                0,
                "{}: snapshot must not carry runtime_error audit events",
                case.file
            );
            // #4708: upgrading a historical schema cross-section must
            // first leave exactly one verified backup; re-checking its
            // integrity proves the file is a complete rollback snapshot.
            let backups = upgrade_backup_files(&state_dir);
            assert_eq!(
                backups.len(),
                1,
                "{}: verified pre-upgrade backup",
                case.file
            );
            let backup = open_readonly(&backups[0])?;
            let backup_integrity: String =
                backup.query_row("PRAGMA integrity_check", [], |row| row.get(0))?;
            assert_eq!(
                backup_integrity, "ok",
                "{}: pre-upgrade backup integrity",
                case.file
            );
            assert_eq!(
                scalar_i64(&backup, "SELECT MAX(version) FROM schema_migrations")?,
                case.source_schema_version,
                "{}: verified backup must retain the source migration ledger",
                case.file
            );
        }

        // Phase 2: startup recovery, cold start, and one dispatch round.
        std::fs::write(
            home.path().join("config.json"),
            r#"{"model":{"default":"openai/gpt-5.4"}}"#,
        )?;
        let mut config = AppConfig::load_with_home(Some(home.path().to_path_buf()))?;
        config.user_home_dir = Some(home.path().to_path_buf());
        let provider = Arc::new(GoldenStubProvider {
            calls: AtomicUsize::new(0),
        });
        let host = RuntimeHost::new_with_provider(config, provider.clone())
            .with_context(|| format!("{}: host startup recovery failed", case.file))?;
        // The daemon performs durable startup reconciliation after host
        // construction (src/main.rs: recover_startup_deferred_observed).
        // The replay must run the same step: without it, #4698-class source
        // revision drift never converges, and repair-blocked sources park
        // their queued inputs forever (provider never dispatched).
        host.recover_orphaned_queue_claims_at_startup()
            .await
            .with_context(|| format!("{}: daemon startup recovery failed", case.file))?;

        for agent_id in case.live_agents {
            let runtime = host
                .get_or_create_agent(agent_id)
                .await
                .with_context(|| format!("{}: cold start of {agent_id}", case.file))?;
            let status = runtime
                .agent_state()
                .await
                .with_context(|| format!("{}: agent_state of {agent_id}", case.file))?
                .status;
            if status == AgentStatus::Stopped {
                host.control_public_agent(agent_id, ControlAction::Start)
                    .await
                    .map_err(anyhow::Error::new)
                    .with_context(|| format!("{}: start {agent_id}", case.file))?;
            }
        }
        for (agent_id, message_id) in case.pending_inputs {
            let deadline = Duration::from_secs(30);
            let settled = tokio::time::timeout(deadline, async {
                loop {
                    let entry = host
                        .runtime_db()
                        .queue_entries()
                        .latest(message_id)?
                        .with_context(|| format!("queue entry {message_id}"))?;
                    if entry.status == QueueEntryStatus::Processed {
                        return Ok::<_, anyhow::Error>(());
                    }
                    sleep(Duration::from_millis(20)).await;
                }
            })
            .await;
            if settled.is_err() {
                if let Ok(connection) = open_readonly(&db_path) {
                    dump_replay_diagnostics(&connection, agent_id, message_id);
                }
            }
            assert!(
                settled.is_ok(),
                "{}: agent {agent_id} never finished its stub dispatch round \
                 (queue {message_id}; provider calls={}); \
                 startup recovery or cold start regressed on this snapshot",
                case.file,
                provider.calls.load(Ordering::SeqCst),
            );
            settled??;
        }

        // The fresh dispatch round: every live agent must accept a new
        // operator input after recovery and finish a Stub round. This is
        // the regression guard for the #4698 fail-closed loop shape, where
        // agents keep receiving and rejecting inputs.
        for agent_id in case.live_agents {
            let message_id = format!("golden-fresh-v{}", case.source_schema_version);
            // The cold-start instance may idle-retire once its pre-queued
            // input settles, so re-activate per round and retry through
            // admission retirements, mirroring the host's own delivery loops.
            let mut admission_retries = 0u32;
            loop {
                let runtime = host
                    .get_or_create_agent(agent_id)
                    .await
                    .with_context(|| format!("{}: reactivation of {agent_id}", case.file))?;
                let mut fresh = MessageEnvelope::new(
                    *agent_id,
                    MessageKind::OperatorPrompt,
                    MessageOrigin::Operator {
                        actor_id: Some("golden-replay".into()),
                        actor_display_name: None,
                    },
                    AuthorityClass::OperatorInstruction,
                    Priority::Normal,
                    MessageBody::Text {
                        text: "golden fresh dispatch round".into(),
                    },
                );
                fresh.id = message_id.clone();
                match runtime.enqueue(fresh).await {
                    Ok(_) => break,
                    Err(error) => {
                        let retiring =
                            describe_runtime_error(&error).code == "runtime_instance_retiring";
                        if retiring && admission_retries < 5 {
                            admission_retries += 1;
                            continue;
                        }
                        return Err(error).with_context(|| {
                            format!("{}: fresh enqueue for {agent_id}", case.file)
                        });
                    }
                }
            }
            let deadline = Duration::from_secs(30);
            let settled = tokio::time::timeout(deadline, async {
                loop {
                    let entry = host
                        .runtime_db()
                        .queue_entries()
                        .latest(&message_id)?
                        .with_context(|| format!("queue entry {message_id}"))?;
                    if entry.status == QueueEntryStatus::Processed {
                        return Ok::<_, anyhow::Error>(());
                    }
                    sleep(Duration::from_millis(20)).await;
                }
            })
            .await;
            if !matches!(&settled, Ok(Ok(()))) {
                if let Ok(connection) = open_readonly(&db_path) {
                    dump_replay_diagnostics(&connection, agent_id, &message_id);
                }
            }
            assert!(
                settled.is_ok(),
                "{}: agent {agent_id} never finished its fresh stub dispatch round \
                 (queue {message_id}; provider calls={})",
                case.file,
                provider.calls.load(Ordering::SeqCst),
            );
            settled??;
        }

        // Post-recovery invariants: quarantines empty, no new runtime_error
        // audit events, and no open WorkItem source-revision inversion.
        let connection = open_readonly(&db_path)?;
        assert_eq!(
            runtime_error_events(&connection)?,
            0,
            "{}: runtime_error audit events after replay",
            case.file
        );
        let inversions = source_revision_inversions(&connection)?;
        assert!(
            inversions.is_empty(),
            "{}: WorkItem source revision inversion after recovery: {inversions:?}",
            case.file
        );
        let quarantine_summary = home.path().join("run/quarantine-summary.json");
        if quarantine_summary.is_file() {
            let summary: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(&quarantine_summary)?)?;
            let entries = summary
                .pointer("/current/entries")
                .and_then(|value| value.as_array())
                .map(|array| array.len())
                .unwrap_or(0);
            assert_eq!(
                entries, 0,
                "{}: quarantined agents during replay (quarantine-summary.json)",
                case.file
            );
        }
        assert!(
            provider.calls.load(Ordering::SeqCst)
                >= case.live_agents.len() + case.pending_inputs.len(),
            "{}: stub provider dispatched fewer rounds than live agents plus pending inputs",
            case.file
        );
        drop(connection);
        host.shutdown().await?;
    }
    Ok(())
}

#[test]
fn pre_v134_incomplete_cutover_and_unsealed_episode_seeds_fail_closed() -> Result<()> {
    let v125_source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/golden_db/v125_pre_canonical_scheduling.sqlite");

    // Negative 1: incomplete or non-db storage_domains row blocks v134 cutover without dropping storage_domains.
    for (status, canonical_source) in [
        ("pending", "db"),
        ("importing", "db"),
        ("failed", "jsonl"),
        ("complete", "jsonl"),
    ] {
        let home = tempdir()?;
        let db_path = home.path().join("runtime.sqlite");
        let lock_path = home.path().join("runtime.lock");
        std::fs::copy(&v125_source, &db_path)?;
        {
            let conn = Connection::open(&db_path)?;
            conn.execute(
                "UPDATE storage_domains SET import_status = ?1, canonical_source = ?2 WHERE domain = 'agent_states'",
                params![status, canonical_source],
            )?;
        }
        let err = RuntimeDb::open_and_migrate(&db_path, &lock_path)
            .err()
            .with_context(|| {
                format!("expected v134 rejection for status={status}, source={canonical_source}")
            })?;
        assert!(
            format!("{err:#}").contains("incomplete or non-db cutover rows remain"),
            "unexpected error: {err:#}"
        );
        let conn = open_readonly(&db_path)?;
        let still_exists: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='storage_domains')",
            [],
            |row| row.get(0),
        )?;
        assert!(
            still_exists,
            "failed v134 cutover must roll back and keep storage_domains intact"
        );
    }

    // Negative 2: unsealed episode_continuity_seeds row with import_required = 1 blocks v134 cutover.
    {
        let home = tempdir()?;
        let db_path = home.path().join("runtime.sqlite");
        let lock_path = home.path().join("runtime.lock");
        std::fs::copy(&v125_source, &db_path)?;
        {
            let conn = Connection::open(&db_path)?;
            conn.execute(
                "INSERT INTO episode_continuity_seeds
                 (seed_id, agent_id, policy_version, boundary_id, identity_incarnation, source_kind,
                  roots_json, candidate_payloads_json, import_required, captured_at)
                 VALUES ('unsealed-seed', 'unsealed-agent', 1, 'boundary', 1, 'legacy_identity_import',
                         '{}', '{}', 1, '2026-10-01T00:00:00Z')",
                [],
            )?;
        }
        let err = RuntimeDb::open_and_migrate(&db_path, &lock_path)
            .err()
            .context("expected v134 rejection for unsealed episode_continuity_seeds")?;
        assert!(
            format!("{err:#}").contains("unsealed legacy episode continuity import seeds remain"),
            "unexpected error: {err:#}"
        );
    }

    Ok(())
}
