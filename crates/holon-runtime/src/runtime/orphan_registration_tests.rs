use anyhow::{Context, Result};
use rusqlite::{types::Value, Connection};
use std::sync::Arc;

use crate::{
    config::AppConfig,
    host::{RuntimeActivationReason, RuntimeHost},
    provider::StubProvider,
    runtime_db::{
        migrations::{apply_migration, ensure_migration_table, MIGRATIONS},
        RuntimeDb,
    },
    types::{
        AgentIdentityRecord, AgentKind, AgentOwnership, AgentProfilePreset, AgentVisibility,
        BriefKind, BriefRecord, Priority, QueueEntryRecord, QueueEntryStatus, TaskKind, TaskRecord,
        TaskStatus, WorkItemRecord, WorkItemState,
    },
};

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

fn rows_on(connection: &Connection, statement: &str) -> Result<Vec<Vec<Value>>> {
    let mut statement = connection.prepare(statement)?;
    let columns = statement.column_count();
    let rows = statement.query_map([], |row| (0..columns).map(|i| row.get(i)).collect())?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

const ORIGINAL_ROWS: &[&str] = &[
    "SELECT work_item_id, agent_id, state, objective, revision, created_at, updated_at, payload_json
       FROM work_items ORDER BY work_item_id",
    // Task ownership adds columns; compare the exact v123 history projection.
    "SELECT task_id, owner_agent_id, parent_agent_id, child_agent_id, kind, status, summary,
       input_target, wait_policy, output_path, result_summary, exit_status, terminal_reentry,
       revision, created_at, updated_at, completed_at, last_turn_id, last_message_id, causation_id,
       correlation_id, payload_json FROM tasks ORDER BY task_id",
    // v130 adds InputEvidence ownership columns to briefs; this preserved-
    // history snapshot pins the pre-upgrade columns instead of SELECT *.
    "SELECT evidence_id, agent_id, turn_id, message_id, task_id, work_item_id, created_at,
       kind, content_ref, content_hash, preview, payload_json, created_event_seq
       FROM briefs ORDER BY evidence_id",
    "SELECT * FROM agent_episode_continuity ORDER BY agent_id, identity_incarnation",
    "SELECT * FROM episode_continuity_seeds ORDER BY seed_id",
    "SELECT message_id, agent_id, priority, status, created_at, updated_at, payload_json
       FROM queue_entries ORDER BY message_id",
];
const WRITES_TO_FORBID: &[&str] = &[
    "SELECT * FROM agent_identities ORDER BY agent_id",
    "SELECT * FROM agent_identity_reservations ORDER BY agent_id",
    "SELECT * FROM current_read_prune_tombstones ORDER BY agent_id, family, record_id",
    "SELECT * FROM dispatch_memory_checkpoints ORDER BY agent_id, identity_incarnation, turn_id",
    "SELECT * FROM input_mutation_receipts ORDER BY 1",
];

fn snapshot(connection: &Connection, statements: &[&str]) -> Result<Vec<Vec<Vec<Value>>>> {
    statements
        .iter()
        .map(|statement| rows_on(connection, statement))
        .collect()
}

fn create_v123(path: &std::path::Path) -> Result<Connection> {
    let mut connection = Connection::open(path)?;
    ensure_migration_table(&connection)?;
    for migration in MIGRATIONS
        .iter()
        .filter(|migration| migration.version <= 123)
    {
        apply_migration(&mut connection, migration)?;
    }
    Ok(connection)
}

fn insert_legacy_queue_entry(connection: &Connection, agent_id: &str) -> Result<()> {
    let at = chrono::Utc::now();
    let row = QueueEntryRecord {
        agent_id: agent_id.into(),
        message_id: format!("queue-{agent_id}"),
        priority: Priority::Normal,
        status: QueueEntryStatus::Queued,
        created_at: at,
        updated_at: at,
    };
    connection.execute(
        "INSERT INTO queue_entries
            (message_id,agent_id,priority,status,created_at,updated_at,payload_json)
         VALUES (?1,?2,'normal','queued',?3,?3,?4)",
        rusqlite::params![
            row.message_id,
            row.agent_id,
            at.to_rfc3339(),
            serde_json::to_string(&row)?
        ],
    )?;
    Ok(())
}

#[test]
fn upgraded_orphan_history_and_unproven_incarnations_cannot_be_registered() -> Result<()> {
    let home = tempfile::tempdir()?;
    let path = home.path().join("runtime.sqlite");
    let lock = home.path().join("runtime.lock");
    let original = {
        let connection = create_v123(&path)?;
        let work = WorkItemRecord::new("only-work", "fixture", WorkItemState::Completed);
        let task = TaskRecord {
            id: "old-task".into(),
            agent_id: "only-task".into(),
            kind: TaskKind::CommandTask,
            status: TaskStatus::Completed,
            created_at: work.created_at,
            updated_at: work.updated_at,
            parent_message_id: None,
            work_item_id: None,
            summary: None,
            detail: None,
            recovery: None,
        };
        let brief = BriefRecord::new("only-brief", BriefKind::Result, "fixture", None, None);
        connection.execute(
            "INSERT INTO work_items
                (work_item_id,agent_id,state,objective,revision,created_at,updated_at,payload_json)
             VALUES (?1,'only-work','completed','fixture',1,?2,?2,?3)",
            rusqlite::params![
                work.id,
                work.created_at.to_rfc3339(),
                serde_json::to_string(&work)?
            ],
        )?;
        connection.execute(
            "INSERT INTO tasks
                (task_id,owner_agent_id,child_agent_id,kind,status,revision,created_at,updated_at,payload_json)
             VALUES (?1,'only-task','referenced-only','command_task','completed',1,?2,?2,?3)",
            rusqlite::params![task.id, task.created_at.to_rfc3339(), serde_json::to_string(&task)?],
        )?;
        connection.execute(
            "INSERT INTO briefs (evidence_id,agent_id,created_at,kind,payload_json)
             VALUES (?1,'only-brief',?2,'result',?3)",
            rusqlite::params![
                brief.id,
                brief.created_at.to_rfc3339(),
                serde_json::to_string(&brief)?
            ],
        )?;
        connection.execute_batch(
            "INSERT INTO agent_episode_continuity
                (agent_id,identity_incarnation,policy_version,mode,seed_id,bound_at)
             VALUES ('only-binding',7,1,'fresh_empty',NULL,'2026-01-01T00:00:00Z');
             INSERT INTO episode_continuity_seeds
                (seed_id,agent_id,policy_version,boundary_id,identity_incarnation,source_kind,
                 roots_json,candidate_payloads_json,import_required,captured_at)
             VALUES ('positive-seed','only-positive-seed',1,'fixture',7,'upgrade_identity','{}','[]',0,'2026-01-01T00:00:00Z'),
                    ('unbound-seed','only-unbound-seed',1,'fixture',NULL,'upgrade_unbound','{}','[]',0,'2026-01-01T00:00:00Z');",
        )?;
        snapshot(&connection, ORIGINAL_ROWS)?
    };

    drop(RuntimeDb::open_and_migrate(&path, &lock)?);
    let backup = std::fs::read_dir(home.path())?
        .collect::<std::io::Result<Vec<_>>>()?
        .into_iter()
        .find(|entry| {
            entry.file_name().to_str().is_some_and(|name| {
                name.starts_with("runtime.sqlite.schema-upgrade.") && name.ends_with(".bak")
            })
        })
        .expect("verified pre-upgrade backup");
    assert_eq!(
        snapshot(&Connection::open(backup.path())?, ORIGINAL_ROWS)?,
        original
    );
    let db = RuntimeDb::open_and_migrate(&path, &lock)?;
    // The ownership upgrade adopts only proven writer rows; the unproven
    // fixture Brief must stay unowned rather than be claimed by migration.
    assert_eq!(
        db.with_read(|connection| {
            Ok(connection.query_row(
                "SELECT identity_incarnation, input_evidence_revision, input_evidence_birth_seq
                 FROM briefs WHERE agent_id='only-brief'",
                [],
                |row| {
                    Ok((
                        row.get::<_, Option<i64>>(0)?,
                        row.get::<_, Option<i64>>(1)?,
                        row.get::<_, Option<i64>>(2)?,
                    ))
                },
            )?)
        })?,
        (None, None, None)
    );
    let before = db.with_read(|connection| snapshot(&connection, WRITES_TO_FORBID))?;
    for (agent_id, reason) in [
        ("only-work", "agent_orphan_records"),
        ("only-task", "agent_orphan_records"),
        ("only-brief", "agent_orphan_records"),
        ("only-unbound-seed", "agent_orphan_records"),
        ("only-binding", "agent_ownership_inconsistent"),
        ("only-positive-seed", "agent_ownership_inconsistent"),
    ] {
        let error = db
            .agent_identities()
            .create_with_relations(&identity(agent_id), &Default::default())
            .expect_err("retained records must not authorize same-ID registration");
        assert!(
            format!("{error:#}").contains(reason),
            "{agent_id}: {error:#}"
        );
    }
    assert_eq!(
        db.with_read(|connection| snapshot(&connection, ORIGINAL_ROWS))?,
        original
    );
    assert_eq!(
        db.with_read(|connection| snapshot(&connection, WRITES_TO_FORBID))?,
        before
    );
    for agent_id in ["unrelated-new", "referenced-only"] {
        db.agent_identities()
            .create_with_relations(&identity(agent_id), &Default::default())?;
        assert_eq!(
            db.agent_identities().latest(agent_id)?.unwrap().incarnation,
            1
        );
        db.with_read(|connection| {
            let binding = connection.query_row(
                "SELECT mode, seed_id FROM agent_episode_continuity WHERE agent_id = ?1",
                [agent_id],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?)),
            )?;
            assert_eq!(binding, ("fresh_empty".to_string(), None));
            Ok(())
        })?;
    }
    Ok(())
}

#[test]
fn upgraded_orphan_qualification_blocks_partition_collapse() -> Result<()> {
    let home = tempfile::tempdir()?;
    let path = home.path().join("runtime.sqlite");
    create_v123(&path)?.execute_batch(
        "INSERT INTO current_read_revisions (agent_id,identity_incarnation,revision)
         VALUES ('only-qualification',7,1);
         INSERT INTO current_read_qualification
            (agent_id,identity_incarnation,family,record_id,revision,qualification_state,content_digest)
         VALUES ('only-qualification',7,'queue','old-entry',1,'absent',NULL);",
    )?;
    let error = RuntimeDb::open_and_migrate(&path, home.path().join("runtime.lock"))
        .err()
        .expect("orphaned qualification must prevent adoption");
    let reason = format!("{error:#}");
    assert!(reason.contains("current_read_prune_tombstones"), "{reason}");
    assert!(reason.contains("only-qualification"), "{reason}");
    Ok(())
}

#[tokio::test]
async fn upgraded_orphan_queue_stays_cold_and_cannot_be_opened_or_recreated() -> Result<()> {
    let home = tempfile::tempdir()?;
    std::fs::write(
        home.path().join("config.json"),
        r#"{"model":{"default":"openai/gpt-5.4"}}"#,
    )?;
    let mut config = AppConfig::load_with_home(Some(home.path().to_path_buf()))?;
    config.user_home_dir = Some(home.path().to_path_buf());
    let path = config.runtime_db_path();
    std::fs::create_dir_all(path.parent().context("runtime DB directory")?)?;
    let default = config.default_agent_id.clone();
    let orphan = "orphan-queue-owner";
    let registered = "registered-owner";
    let original = {
        let old = create_v123(&path)?;
        let owner = identity(registered);
        old.execute(
            "INSERT INTO agent_identities
                (agent_id,kind,visibility,ownership,profile_preset,status,created_at,updated_at,payload_json)
             VALUES (?1,'named','public','self_owned','public_named','active',?2,?2,?3)",
            rusqlite::params![registered, owner.created_at.to_rfc3339(), serde_json::to_string(&owner)?],
        )?;
        old.execute(
            "INSERT INTO agent_episode_continuity
                (agent_id,identity_incarnation,policy_version,mode,seed_id,bound_at)
             VALUES (?1,1,1,'fresh_empty',NULL,?2)",
            rusqlite::params![registered, owner.created_at.to_rfc3339()],
        )?;
        // The retired scope revision is retained for compatibility, not recovery.
        old.execute(
            "INSERT INTO current_read_revisions (agent_id,identity_incarnation,revision)
             VALUES (?1,1,0)",
            [registered],
        )?;
        insert_legacy_queue_entry(&old, &default)?;
        insert_legacy_queue_entry(&old, orphan)?;
        snapshot(&old, ORIGINAL_ROWS)?
    };
    let standalone_data = home.path().join("standalone");
    let standalone_state = standalone_data.join(".holon/state");
    std::fs::create_dir_all(&standalone_state)?;
    let standalone_path = standalone_state.join("runtime.sqlite");
    std::fs::copy(&path, &standalone_path)?;

    let provider = Arc::new(StubProvider::new("fixture, no network"));
    let host = RuntimeHost::new_with_provider(config.clone(), provider.clone())?;
    let before = host
        .runtime_db()
        .with_read(|connection| snapshot(&connection, WRITES_TO_FORBID))?;
    assert_eq!(
        host.runtime_db().with_read(|connection| rows_on(
            connection,
            "SELECT identity_incarnation,current_read_revision FROM queue_entries ORDER BY message_id",
        ))?,
        vec![vec![Value::Null, Value::Null]; 2],
    );
    assert!(host
        .recover_orphaned_queue_claims_at_startup()
        .await?
        .is_empty());
    assert_eq!(host.list_agents().await?.len(), 1);
    host.operator_agent_read_storage(registered)?;
    for agent_id in [&default[..], orphan] {
        assert!(!host.has_runtime_entry_for_fixture(agent_id).await);
        assert_orphan(host.operator_agent_read_storage(agent_id));
        assert_orphan(
            host.activate_agent(agent_id, RuntimeActivationReason::OperatorControl)
                .await,
        );
        assert_orphan(
            host.runtime_db()
                .agent_identities()
                .reincarnate_with_bootstrap_and_relations(
                    agent_id,
                    "fixture",
                    &super::input_evidence_budget::InputEvidenceBudgetLedger::new(
                        Default::default(),
                    )?,
                    |_| panic!("no recreation builder may run without a tombstone"),
                ),
        );
    }
    assert_orphan(host.create_named_agent(orphan, None).await);
    // The existing fallback selects the registered agent, never the orphan.
    assert_eq!(host.config().default_agent_id, registered);
    host.shutdown().await?;
    drop(host);

    assert_orphan(super::RuntimeHandle::new(
        default.clone(),
        standalone_data,
        super::InitialWorkspaceBinding::Detached,
        "http://127.0.0.1:1".into(),
        provider.clone(),
        default,
        super::tests::support::context_config(),
    ));
    let standalone =
        RuntimeDb::open_and_migrate(&standalone_path, standalone_state.join("runtime.lock"))?;
    assert_eq!(
        standalone.with_read(|c| snapshot(c, ORIGINAL_ROWS))?,
        original
    );
    assert_eq!(
        standalone.with_read(|c| snapshot(c, WRITES_TO_FORBID))?,
        before
    );

    let reopened = RuntimeHost::new_with_provider(config, provider)?;
    assert_eq!(
        reopened
            .runtime_db()
            .with_read(|c| snapshot(c, ORIGINAL_ROWS))?,
        original
    );
    assert_eq!(
        reopened
            .runtime_db()
            .with_read(|c| snapshot(c, WRITES_TO_FORBID))?,
        before
    );
    assert!(reopened
        .recover_orphaned_queue_claims_at_startup()
        .await?
        .is_empty());
    reopened.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn default_runtime_cannot_claim_orphan_when_no_registered_fallback_exists() -> Result<()> {
    let home = tempfile::tempdir()?;
    std::fs::write(
        home.path().join("config.json"),
        r#"{"model":{"default":"openai/gpt-5.4"}}"#,
    )?;
    let mut config = AppConfig::load_with_home(Some(home.path().to_path_buf()))?;
    config.user_home_dir = Some(home.path().to_path_buf());
    let path = config.runtime_db_path();
    std::fs::create_dir_all(path.parent().context("runtime DB directory")?)?;
    let agent_id = config.default_agent_id.clone();
    {
        let old = create_v123(&path)?;
        insert_legacy_queue_entry(&old, &agent_id)?;
    }

    let host = RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("offline")))?;
    assert_eq!(host.config().default_agent_id, agent_id);
    let before = host
        .runtime_db()
        .with_read(|c| Ok((snapshot(c, ORIGINAL_ROWS)?, snapshot(c, WRITES_TO_FORBID)?)))?;
    assert_orphan(host.default_runtime().await);
    assert!(!host.has_runtime_entry_for_fixture(&agent_id).await);
    assert_eq!(
        host.runtime_db()
            .with_read(|c| { Ok((snapshot(c, ORIGINAL_ROWS)?, snapshot(c, WRITES_TO_FORBID)?)) })?,
        before
    );
    host.shutdown().await?;
    Ok(())
}

#[test]
fn orphan_audit_and_continuation_block_registration_and_reincarnation() -> Result<()> {
    let home = tempfile::tempdir()?;
    let db = RuntimeDb::open_and_migrate(
        home.path().join("runtime.sqlite"),
        home.path().join("runtime.lock"),
    )?;
    let cases = [
        ("raw-audit", "agent_orphan_records"),
        ("only-continuation", "agent_orphan_records"),
        ("owned-audit", "agent_ownership_inconsistent"),
        ("owned-queue", "agent_ownership_inconsistent"),
        ("only-prune", "agent_ownership_inconsistent"),
    ];
    db.transaction(|tx| {
        tx.execute_batch(
            "INSERT INTO audit_events
               (audit_event_id,agent_id,kind,created_at,data_json,event_seq,identity_incarnation,current_read_revision)
             VALUES ('raw-event','raw-audit','fixture','now','{}',1,NULL,NULL),
                    ('owned-event','owned-audit','fixture','now','{}',1,3,7);
             INSERT INTO work_item_continuations
               (continuation_id,agent_id,suspended_work_item_id,active_work_item_id,
                return_policy,state,created_at,updated_at,payload_json)
             VALUES ('orphan-cont','only-continuation','missing-a','missing-b','resume','active','now','now','{}');
             INSERT INTO current_read_prune_tombstones
               (agent_id,family,record_id,prune_revision)
             VALUES ('only-prune','event','pruned-event',7);",
        )?;
        insert_legacy_queue_entry(tx, "owned-queue")?;
        tx.execute(
            "UPDATE queue_entries SET identity_incarnation=3,current_read_revision=7
             WHERE agent_id='owned-queue'",
            [],
        )?;
        Ok(())
    })?;
    let statements = [
        "SELECT * FROM audit_events ORDER BY audit_event_id",
        "SELECT * FROM queue_entries ORDER BY message_id",
        "SELECT * FROM work_item_continuations ORDER BY continuation_id",
        "SELECT * FROM current_read_prune_tombstones ORDER BY agent_id",
    ];
    let before = db.with_read(|connection| snapshot(connection, &statements))?;
    let ledger = super::input_evidence_budget::InputEvidenceBudgetLedger::new(Default::default())?;
    for (agent_id, reason) in cases {
        let identities = db.agent_identities();
        let registration = identities
            .create_with_relations(&identity(agent_id), &Default::default())
            .expect_err("orphaned records must not authorize registration");
        assert!(
            format!("{registration:#}").contains(reason),
            "{registration:#}"
        );
        let rebuild = identities
            .reincarnate_with_bootstrap_and_relations(agent_id, "fixture", &ledger, |_| {
                panic!("rebuild callback ran without a canonical identity")
            })
            .expect_err("orphaned records must not authorize reincarnation");
        assert!(format!("{rebuild:#}").contains(reason), "{rebuild:#}");
        assert!(identities.latest(agent_id)?.is_none());
    }
    assert_eq!(
        db.with_read(|connection| snapshot(connection, &statements))?,
        before
    );
    Ok(())
}

#[track_caller]
fn assert_orphan<T>(result: Result<T, impl std::fmt::Display>) {
    match result {
        Ok(_) => panic!("orphan owner unexpectedly admitted"),
        Err(error) => assert!(
            format!("{error:#}").contains("agent_orphan_records"),
            "{error:#}"
        ),
    }
}
