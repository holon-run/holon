use std::collections::BTreeMap;

use super::*;
use crate::{
    domain::execution_protocol::{
        AdmittedFences, ExecutionAttempt, ExecutionAttemptState, ExecutionBinding, ExecutionOrigin,
        ExecutionPriority, ExecutionProtocolState, ExecutionProvenance, ExecutionSource,
        ExecutionSourceIdentity, ExecutionTrust,
    },
    runtime_db::{
        evidence::upsert_agent_identity_tx,
        transitions::{execution_protocol_repository::load_state_unchecked_tx, persist_state_tx},
    },
    types::{
        AgentKind, AgentOwnership, AgentProfilePreset, AgentVisibility, AuditEvent, AuthorityClass,
        BriefKind, BriefRecord, CallbackDeliveryMode, ExternalTriggerStatus, MessageBody,
        MessageEnvelope, MessageKind, MessageOrigin, Priority, TaskKind, TaskRecord, TaskStatus,
    },
};

fn fixture() -> Result<(tempfile::TempDir, RuntimeDb)> {
    let dir = tempfile::tempdir()?;
    let db = RuntimeDb::open_and_migrate(
        dir.path().join("runtime.sqlite"),
        dir.path().join("runtime.lock"),
    )?;
    for id in ["a", "b"] {
        let identity = AgentIdentityRecord::new(
            id,
            AgentKind::Named,
            AgentVisibility::Public,
            AgentOwnership::SelfOwned,
            AgentProfilePreset::PublicNamed,
            None,
            None,
        );
        db.transaction(|tx| upsert_agent_identity_tx(tx, &identity))?;
    }
    Ok((dir, db))
}

fn fence(db: &RuntimeDb) -> Result<()> {
    let revision = db.transaction(|tx| Ok(identity_tx(tx, "a")?.revision))?;
    db.agent_deletions().begin("a", revision, "test", false)?;
    Ok(())
}

fn legacy_fixture(bound: bool) -> Result<(tempfile::TempDir, RuntimeDb)> {
    legacy_fixture_with_work_shadow(bound, false)
}

fn legacy_fixture_with_work_shadow(
    bound: bool,
    work_shadow: bool,
) -> Result<(tempfile::TempDir, RuntimeDb)> {
    use super::super::{
        evidence::{append_message_tx, upsert_agent_state_tx},
        migrations::{apply_migration, ensure_migration_table, MIGRATIONS},
        repositories::{upsert_task_tx, upsert_timer_tx},
    };
    use crate::types::{TimerRecord, TimerStatus};

    let dir = tempfile::tempdir()?;
    let path = dir.path().join("runtime.sqlite");
    let mut connection = rusqlite::Connection::open(&path)?;
    ensure_migration_table(&connection)?;
    for migration in MIGRATIONS
        .iter()
        .filter(|migration| migration.version <= 89)
    {
        apply_migration(&mut connection, migration)?;
    }
    let a = AgentIdentityRecord::new(
        "a",
        AgentKind::Named,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    let tx = connection.transaction()?;
    for agent in ["a", "b"] {
        let mut identity = a.clone();
        identity.agent_id = agent.into();
        if bound || agent == "b" {
            upsert_agent_identity_tx(&tx, &identity)?;
        }
        let mut state = AgentState::new(agent);
        state.status = AgentStatus::Stopped;
        upsert_agent_state_tx(&tx, &state)?;
        if work_shadow {
            let mut work = crate::types::WorkItemRecord::new(
                agent,
                format!("legacy work for {agent}"),
                crate::types::WorkItemState::Completed,
            );
            work.id = format!("legacy-work-{agent}");
            tx.execute(
                    "INSERT INTO work_items
                       (work_item_id,agent_id,state,objective,revision,created_at,updated_at,payload_json)
                     VALUES(?1,?2,'completed',?3,?4,?5,?6,?7)",
                    params![work.id, work.agent_id, work.objective, work.revision,
                        work.created_at.to_rfc3339(), work.updated_at.to_rfc3339(),
                        serde_json::to_string(&work)?],
                )?;
        }
        let mut message = MessageEnvelope::new(
            agent,
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: None,
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: format!("legacy private content of {agent}"),
            },
        );
        message.id = format!("legacy-message-{agent}");
        append_message_tx(&tx, &message)?;
        upsert_task_tx(
            &tx,
            &TaskRecord {
                id: format!("legacy-task-{agent}"),
                agent_id: agent.into(),
                kind: TaskKind::CommandTask,
                status: TaskStatus::Completed,
                created_at: Utc::now(),
                updated_at: Utc::now(),
                parent_message_id: None,
                work_item_id: None,
                summary: Some(format!("legacy private result of {agent}")),
                detail: None,
                recovery: None,
            },
        )?;
        upsert_timer_tx(
            &tx,
            &TimerRecord {
                id: format!("legacy-timer-{agent}"),
                agent_id: agent.into(),
                created_at: Utc::now(),
                paused_remaining_ms: None,
                schedule_generation: 0,
                calendar: None,
                duration_ms: 1000,
                interval_ms: None,
                repeat: false,
                status: TimerStatus::Completed,
                content: holon_domain::TimerContent::from_legacy_summary(Some(format!(
                    "legacy private timer of {agent}"
                ))),
                next_fire_at: None,
                last_fired_at: None,
                fire_count: 1,
            },
        )?;
    }
    tx.commit()?;
    if work_shadow {
        for migration in MIGRATIONS
            .iter()
            .filter(|migration| (90..125).contains(&migration.version))
        {
            apply_migration(&mut connection, migration)?;
        }
        let tx = connection.transaction()?;
        for agent in ["a", "b"] {
            tx.execute(
                "INSERT INTO work_domain_records
                     (agent_id,identity_incarnation,family,record_id,revision,availability)
                     VALUES(?1,1,'wait',?1,1,'pruned')",
                [agent],
            )?;
            tx.execute(
                "INSERT INTO work_domain_seed_recovery_current
                     SELECT seed_id,'wait',?1,'original','cancelled',1
                     FROM episode_continuity_seeds WHERE agent_id=?1",
                [agent],
            )?;
        }
        // The unbound seed was captured above. Its positive work shadow
        // must have a proven owner before the private-key migration.
        if !bound {
            upsert_agent_identity_tx(&tx, &a)?;
        }
        tx.commit()?;
    }
    drop(connection);
    let db = RuntimeDb::open_and_migrate(path, dir.path().join("runtime.lock"))?;
    if !bound && !work_shadow {
        db.transaction(|tx| upsert_agent_identity_tx(tx, &a))?;
    }
    Ok((dir, db))
}

fn message(db: &RuntimeDb, agent: &str, id: &str) -> Result<()> {
    let mut message = MessageEnvelope::new(
        agent,
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: format!("private content of {agent}"),
        },
    );
    message.id = id.into();
    db.messages().upsert_with_index_changes(
        &message,
        &[super::super::index_outbox::RuntimeIndexChange::for_message(
            &message,
        )],
    )?;
    Ok(())
}

fn callback_message(db: &RuntimeDb, agent: &str, trigger_id: &str) -> Result<()> {
    let mut message = MessageEnvelope::new(
        agent,
        MessageKind::CallbackEvent,
        MessageOrigin::Callback {
            descriptor_id: trigger_id.into(),
            source: None,
        },
        AuthorityClass::IntegrationSignal,
        Priority::Normal,
        MessageBody::Text {
            text: format!("private content of {agent}"),
        },
    );
    message.id = format!("callback-message-{agent}");
    db.messages().upsert_with_index_changes(
        &message,
        &[super::super::index_outbox::RuntimeIndexChange::for_message(
            &message,
        )],
    )?;
    Ok(())
}

fn history_event(db: &RuntimeDb, agent: &str) -> Result<()> {
    db.append_offline_observation_event(
        agent,
        &AuditEvent::legacy("deletion_history", serde_json::json!({"agent_id": agent})),
    )?;
    Ok(())
}

fn attempt(db: &RuntimeDb) -> Result<()> {
    let attempt = ExecutionAttempt {
        input_projection: None,
        attempt_id: "attempt-a".into(),
        agent_id: "a".into(),
        source_message_id: Some("message-a".into()),
        source: ExecutionSource {
            identity: ExecutionSourceIdentity::QueueMessage {
                message_id: "message-a".into(),
            },
            generation: 1,
        },
        binding: ExecutionBinding::Conversation {
            interaction_id: "interaction-a".into(),
        },
        provenance: ExecutionProvenance {
            origin: ExecutionOrigin::Operator,
            trust: ExecutionTrust::OperatorInstruction,
            priority: ExecutionPriority::Normal,
            correlation_id: None,
            causation_id: None,
        },
        admitted_fences: AdmittedFences {
            source_revision: 1,
            work_item_source_revision: None,
            work_item_generation: None,
            rejoin: None,
            agent_control_revision: 1,
            host_registry_revision: 1,
        },
        state: ExecutionAttemptState::Open,
        run_id: Some("run-a".into()),
        turn_id: Some("turn-open".into()),
        recovery_of_attempt_id: None,
        terminal_outcome_id: None,
        admitted_at: Utc::now().to_rfc3339(),
        terminal_at: None,
    };
    let state = ExecutionProtocolState {
        agent_id: "a".into(),
        attempts: BTreeMap::from([(attempt.attempt_id.clone(), attempt)]),
        work_items: BTreeMap::new(),
        outcomes: BTreeMap::new(),
    };
    db.transaction(|tx| persist_state_tx(tx, &state))
}

fn task(db: &RuntimeDb, agent: &str, id: &str, detail: Option<serde_json::Value>) -> Result<()> {
    let now = Utc::now();
    db.tasks().upsert(&TaskRecord {
        id: id.into(),
        agent_id: agent.into(),
        kind: TaskKind::CommandTask,
        status: TaskStatus::Completed,
        created_at: now,
        updated_at: now,
        parent_message_id: None,
        work_item_id: None,
        summary: Some("private result".into()),
        detail,
        recovery: None,
    })?;
    Ok(())
}

fn memory(db: &RuntimeDb) -> Result<()> {
    db.transaction(|tx| {
            tx.execute_batch(
                "CREATE TABLE memory_documents (
                    document_key TEXT PRIMARY KEY, agent_id TEXT NOT NULL, body TEXT NOT NULL);
                 CREATE VIRTUAL TABLE memory_documents_fts USING fts5(document_key UNINDEXED,body);
                 CREATE TABLE memory_documents_fts_rows(document_key TEXT PRIMARY KEY,fts_rowid INTEGER);
                 CREATE TABLE memory_index_pending_sources(document_key TEXT PRIMARY KEY,agent_id TEXT,source_id TEXT);
                 CREATE TABLE memory_index_source_state(document_key TEXT PRIMARY KEY,agent_id TEXT,source_id TEXT);
                 CREATE TABLE memory_index_cursors(agent_id TEXT PRIMARY KEY,last_change_seq INTEGER);
                 CREATE TABLE memory_index_rebuild_jobs(agent_id TEXT PRIMARY KEY,generation TEXT);",
            )?;
            for agent in ["a", "b"] {
                tx.execute("INSERT INTO memory_documents VALUES (?1,?1,'secret body')", [agent])?;
                tx.execute("INSERT INTO memory_documents_fts(document_key,body) VALUES (?1,'secret body')", [agent])?;
                tx.execute("INSERT INTO memory_documents_fts_rows VALUES (?1,1)", [agent])?;
                for table in ["memory_index_pending_sources", "memory_index_source_state"] {
                    tx.execute(&format!("INSERT INTO {table} VALUES (?1,?1,?2)"),
                               params![agent,format!("message-{agent}")])?;
                }
                tx.execute("INSERT INTO memory_index_cursors VALUES (?1,9)", [agent])?;
                tx.execute("INSERT INTO memory_index_rebuild_jobs VALUES (?1,'rebuild')", [agent])?;
            }
            Ok(())
        })
}

fn snapshot(db: &RuntimeDb) -> Result<Vec<String>> {
    db.transaction(|tx| {
            let mut result = Vec::new();
            for table in [
                "turn_records",
                "queue_entries",
                "execution_protocol_attempts",
                "execution_protocol_outcomes",
                "conversation_turn_revisions",
                "conversation_source_revisions",
                "external_triggers",
                "messages",
                "wait_conditions",
                "audit_events",
                "runtime_index_outbox",
            ] {
                let value = match table {
                    "conversation_turn_revisions" => "json_object('turn',turn_id,'summary',summary_revision,'detail',detail_revision,'settled',result_settled)",
                    "conversation_source_revisions" => "json_object('source',source_id,'revision',revision)",
                    "audit_events" => "json(data_json)",
                    "runtime_index_outbox" => "json_object('seq',change_seq,'agent',agent_id,'source',source_ref)",
                    _ => "json(payload_json)",
                };
                let mut statement = tx.prepare(&format!("SELECT json_group_array({value}) FROM {table}"))?;
                result.push(statement.query_row([], |row| row.get(0))?);
            }
            Ok(result)
        })
}

fn fixed_delete_guards(db: &RuntimeDb) -> Result<Vec<(String, String)>> {
    // INSERT/UPDATE and unrelated triggers must survive too.
    db.transaction(|tx| {
        let mut statement = tx.prepare(
            "SELECT name,sql FROM sqlite_master WHERE type='trigger'
                 ORDER BY name",
        )?;
        let guards = statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(guards)
    })
}

fn private_rows(db: &RuntimeDb, agent_id: &str) -> Result<Vec<(String, Vec<String>)>> {
    db.transaction(|tx| {
        let mut snapshot = Vec::new();
        for (table, predicate) in private_history_selections_tx(tx)? {
            let mut statement = tx.prepare(&format!(
                "SELECT * FROM {} WHERE {predicate}",
                quoted(table)
            ))?;
            let count = statement.column_count();
            let mut rows = statement
                .query_map([agent_id], |row| {
                    (0..count)
                        .map(|column| row.get::<_, rusqlite::types::Value>(column))
                        .collect::<rusqlite::Result<Vec<_>>>()
                })?
                .map(|row| row.map(|values| format!("{values:?}")))
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows.sort();
            snapshot.push((table.to_owned(), rows));
        }
        Ok(snapshot)
    })
}

#[test]
fn receipt_scope_lookup_uses_index_and_preserves_multi_scope_membership() -> Result<()> {
    let connection = rusqlite::Connection::open_in_memory()?;
    connection.execute_batch(
        "CREATE TABLE input_mutation_receipts(
                command_nonce TEXT PRIMARY KEY,
                scopes_json TEXT NOT NULL,
                outcome_json TEXT NOT NULL
             );",
    )?;
    for (nonce, scopes) in [
        ("single", r#"[{"agent_id":"child"}]"#),
        ("multi", r#"[{"agent_id":"parent"},{"agent_id":"child"}]"#),
        ("unrelated", r#"[{"agent_id":"other"}]"#),
    ] {
        connection.execute(
            "INSERT INTO input_mutation_receipts VALUES(?1,?2,'{}')",
            (nonce, scopes),
        )?;
    }
    connection.execute_batch(RECEIPT_SCOPE_INDEX_SCHEMA)?;
    let sql = format!("SELECT command_nonce FROM input_mutation_receipts WHERE {RECEIPT_MEMBER}");
    let mut selected = connection
        .prepare(&sql)?
        .query_map(["child"], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    selected.sort();
    assert_eq!(selected, ["multi", "single"]);
    let plan = connection
        .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))?
        .query_map(["missing"], |row| row.get::<_, String>(3))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    assert!(plan
        .iter()
        .any(|step| step.contains("idx_input_mutation_receipt_single_agent")));
    assert!(!plan
        .iter()
        .any(|step| step.contains("SCAN input_mutation_receipts")));
    Ok(())
}

#[test]
fn agent_deletion_clears_recent_notifications_and_their_causes() -> Result<()> {
    let (_dir, db) = fixture()?;
    for agent in ["a", "b"] {
        let mut brief = BriefRecord::new(agent, BriefKind::Result, "reply", None, None);
        brief.id = format!("brief-{agent}");
        db.evidence().append_brief(&brief)?;
        db.transaction(|tx| {
            tx.execute(
                "INSERT INTO operator_inbox_recent
                        (principal_id, brief_id, agent_id, priority, created_at)
                     VALUES ('recipient', ?1, ?2, 1, ?3)",
                params![brief.id, agent, brief.created_at.to_rfc3339()],
            )?;
            tx.execute(
                "INSERT INTO operator_inbox_causes (principal_id, priority, cause_id, brief_id)
                     VALUES ('recipient', 1, ?1, ?2)",
                params![format!("input-{agent}"), brief.id],
            )?;
            Ok(())
        })?;
    }

    fence(&db)?;
    settle_execution(&db, "a", 1, Utc::now())?;
    purge_private_history(&db, "a", 1, Utc::now())?;
    assert_private_history_cleared(&db, "a")?;

    db.transaction(|tx| {
        for table in ["operator_inbox_recent", "operator_inbox_causes"] {
            let mut stmt = tx.prepare(&format!("SELECT brief_id FROM {table}"))?;
            let brief_ids = stmt
                .query_map([], |row| row.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            assert_eq!(brief_ids, ["brief-b"], "{table}");
        }
        Ok(())
    })
}

#[test]
fn migrated_schema_has_explicit_deletion_ownership() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = RuntimeDb::open_and_migrate(
        dir.path().join("runtime.sqlite"),
        dir.path().join("runtime.lock"),
    )?;
    let unclassified = db.transaction(unclassified_ownership_schema)?;
    assert!(
        unclassified.is_empty(),
        "unclassified deletion ownership in final schema: {unclassified:?}"
    );
    Ok(())
}

#[test]
fn new_domain_schema_has_explicit_deletion_ownership() {
    // Only the shared cut's counts/digest/observed flags are content-free;
    // its per-agent fixed rows still require private deletion selectors.
    for schema in [
        holon_storage::schema::EPISODE_CONTINUITY_SCHEMA,
        holon_storage::schema::INPUT_EVIDENCE_SCHEMA,
        super::super::work_snapshot::WORK_DOMAIN_SCHEMA,
        holon_storage::schema::TASK_DOMAIN_SCHEMA,
        holon_storage::schema::SCHEDULING_SCHEMA,
        holon_storage::schema::CANONICAL_SCHEDULING_OWNERSHIP_SCHEMA,
        super::super::dispatch_memory::DISPATCH_MEMORY_SCHEMA,
        holon_storage::schema::INPUT_MUTATION_RECEIPT_SCHEMA,
        holon_storage::schema::CURRENT_READ_WRITES_SCHEMA,
        holon_storage::schema::CANONICAL_WORK_OWNERSHIP_SCHEMA,
        holon_storage::schema::COMMAND_TASK_CREATION_SCHEMA,
        holon_storage::schema::TASK_STOP_SCHEMA,
        holon_storage::schema::CONTROL_TRANSITION_SCHEMA,
        holon_storage::schema::INPUT_NATIVE_BIRTH_SCHEMA,
        include_str!("../episode_snapshot_task_queries.rs"),
    ] {
        for declaration in schema
            .lines()
            .filter_map(|line| line.trim().strip_prefix("CREATE TABLE "))
        {
            let name = declaration
                .strip_prefix("IF NOT EXISTS ")
                .unwrap_or(declaration)
                .split_whitespace()
                .next()
                .unwrap();
            assert!(
                holon_storage::migrations::RETIRED_SHADOW_QUALIFICATION_TABLES.contains(&name)
                    || PRIVATE_TABLES
                        .iter()
                        .chain(DOMAIN_DEPENDENT_TABLES)
                        .chain(COMMAND_DEPENDENT_TABLES)
                        .any(|(table, _)| *table == name),
                "unclassified domain table {name}"
            );
        }
    }
}

#[test]
fn scheduling_and_task_prune_tombstones_are_private_history() -> Result<()> {
    let (_dir, db) = fixture()?;
    let domains = [
        ("scheduling_prune_tombstones", "timer"),
        ("task_prune_tombstones", "result_settlement"),
    ];
    db.transaction(|tx| {
        for (table, family) in domains {
            let insert = format!(
                "INSERT INTO {table}
                     (agent_id, family, record_id, prune_revision)
                     VALUES (?1, ?2, 'shared-id', ?3)"
            );
            tx.execute(&insert, params!["a", family, 7])?;
            tx.execute(&insert, params!["b", family, 9])?;
        }
        tx.execute_batch(
            "INSERT INTO task_prune_tombstones
                    (agent_id,family,record_id,prune_revision,
                     reply_message_id,parent_turn_id)
                 VALUES('a','task','relation-a',7,'private-reply','private-parent'),
                       ('b','task','relation-b',9,'unrelated-reply','unrelated-parent');",
        )?;
        Ok(())
    })?;

    fence(&db)?;
    settle_execution(&db, "a", 1, Utc::now())?;
    let before = private_rows(&db, "a")?;
    let archive = export_private_history(&db, "a", 1)?;
    for (table, family) in domains {
        if table == "task_prune_tombstones" {
            let rows = archive["tables"][table].as_array().unwrap();
            assert_eq!(rows.len(), 2);
            assert!(rows.contains(&serde_json::json!({
                "agent_id": "a", "family": family,
                "record_id": "shared-id", "prune_revision": 7,
                "reply_message_id": null, "parent_turn_id": null,
            })));
            assert!(rows.contains(&serde_json::json!({
                "agent_id": "a", "family": "task",
                "record_id": "relation-a", "prune_revision": 7,
                "reply_message_id": "private-reply", "parent_turn_id": "private-parent",
            })));
            continue;
        }
        assert_eq!(
            archive["tables"][table],
            serde_json::json!([{
                "agent_id": "a",
                "family": family,
                "record_id": "shared-id",
                "prune_revision": 7,
            }])
        );
    }
    assert_eq!(before, private_rows(&db, "a")?);

    purge_private_history(&db, "a", 1, Utc::now())?;
    assert_private_history_cleared(&db, "a")?;
    db.transaction(|tx| {
        for (table, family) in domains {
            let remaining: (String, i64) = tx.query_row(
                &format!(
                    "SELECT agent_id, prune_revision FROM {table}
                              WHERE family = ?1 AND record_id = 'shared-id'"
                ),
                [family],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            assert_eq!(remaining, ("b".to_owned(), 9));
        }
        let remaining: (String, String) = tx.query_row(
            "SELECT reply_message_id,parent_turn_id FROM task_prune_tombstones
                 WHERE family='task' AND record_id='relation-b'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        assert_eq!(
            remaining,
            ("unrelated-reply".into(), "unrelated-parent".into())
        );
        tx.execute(
            "INSERT INTO task_prune_tombstones
                 (agent_id,family,record_id,prune_revision)
                 VALUES('a','task','leftover',7)",
            [],
        )?;
        Ok(())
    })?;
    let error = assert_private_history_cleared(&db, "a").unwrap_err();
    assert!(error
        .to_string()
        .contains("private history remains in task_prune_tombstones"));
    Ok(())
}

mod birth_sequence_tests;
pub(super) mod handoff_tests;

#[test]
fn legacy_seed_archive_and_purge_clear_bound_and_unbound_domains_without_unsealing() -> Result<()> {
    for bound in [true, false] {
        let (dir, db) = legacy_fixture_with_work_shadow(bound, true)?;
        db.transaction(|tx| {
            let source: String = tx.query_row(
                "SELECT source_kind FROM episode_continuity_seeds WHERE agent_id='a'",
                [],
                |row| row.get(0),
            )?;
            assert_eq!(
                source,
                if bound {
                    "upgrade_identity"
                } else {
                    "upgrade_unbound"
                }
            );
            assert!(tx.query_row("PRAGMA foreign_keys", [], |row| row.get::<_, bool>(0))?);
            Ok(())
        })?;
        fence(&db)?;
        settle_execution(&db, "a", 1, Utc::now())?;
        let guards = fixed_delete_guards(&db)?;
        let foreign = private_rows(&db, "b")?;
        let before = snapshot(&db)?;
        let archive = export_private_history(&db, "a", 1)?;
        assert_eq!(before, snapshot(&db)?, "archive must remain read-only");
        let exported = archive["tables"].as_object().unwrap();
        for table in [
            "episode_continuity_seeds",
            "work_items",
            "work_prune_tombstones",
            "messages",
            "tasks",
            "timers",
        ] {
            assert!(!exported[table].as_array().unwrap().is_empty(), "{table}");
        }
        assert!(serde_json::to_string(&archive)?.contains("legacy private content of a"));
        assert!(!serde_json::to_string(&archive)?.contains("legacy private content of b"));
        let counts = db.transaction(|tx| {
            exported
                .iter()
                .map(|(table, rows)| {
                    let count: usize = tx.query_row(
                        &format!("SELECT COUNT(*) FROM {}", quoted(table)),
                        [],
                        |row| row.get(0),
                    )?;
                    Ok((table.clone(), count, rows.as_array().unwrap().len()))
                })
                .collect::<Result<Vec<_>>>()
        })?;
        purge_private_history(&db, "a", 1, Utc::now())?;
        assert_private_history_cleared(&db, "a")?;
        let inspection = rusqlite::Connection::open(dir.path().join("runtime.sqlite"))?;
        assert!(!inspection
            .prepare("PRAGMA foreign_key_check")?
            .query([])?
            .next()?
            .is_some());
        assert_eq!(guards, fixed_delete_guards(&db)?);
        assert_eq!(foreign, private_rows(&db, "b")?);
        db.transaction(|tx| {
            for (table, before, removed) in &counts {
                let remaining: usize = tx.query_row(
                    &format!("SELECT COUNT(*) FROM {}", quoted(table)),
                    [],
                    |row| row.get(0),
                )?;
                assert_eq!(remaining, before - removed, "{table}");
            }
            // A stale completion proof must not mask a residual tombstone row
            // or let the reincarnation guard admit a replacement.
            tx.execute(
                "INSERT INTO work_prune_tombstones
                     (agent_id,family,record_id,prune_revision)
                     VALUES('a','wait','residual-tombstone',1)",
                [],
            )?;
            assert!(assert_private_history_cleared_tx(tx, "a").is_err());
            Ok(())
        })?;
        purge_private_history(&db, "a", 1, Utc::now())?;
        assert_private_history_cleared(&db, "a")?;
    }
    Ok(())
}

#[test]
fn fixed_domain_delete_guards_are_restored_on_purge_failure() -> Result<()> {
    for fault in ["delete", "proof"] {
        let (_dir, db) = legacy_fixture(true)?;
        fence(&db)?;
        settle_execution(&db, "a", 1, Utc::now())?;
        let guards = fixed_delete_guards(&db)?;
        db.transaction(|tx| {
            let event = if fault == "delete" {
                "BEFORE DELETE ON messages"
            } else {
                "BEFORE UPDATE ON runtime_metadata WHEN NEW.key='agent_deletion_cleanup:a'"
            };
            tx.execute_batch(&format!(
                "CREATE TRIGGER reject_domain_purge {event}
                     BEGIN SELECT RAISE(ABORT,'domain-purge-fault'); END;"
            ))?;
            Ok(())
        })?;
        let failure_guards = fixed_delete_guards(&db)?;
        let own = private_rows(&db, "a")?;
        let foreign = private_rows(&db, "b")?;
        let error = purge_private_history(&db, "a", 1, Utc::now()).unwrap_err();
        assert!(format!("{error:#}").contains("domain-purge-fault"));
        assert_eq!(failure_guards, fixed_delete_guards(&db)?);
        assert_eq!(own, private_rows(&db, "a")?);
        assert_eq!(foreign, private_rows(&db, "b")?);
        db.transaction(|tx| {
            assert!(!proof_tx(tx, "a")?.unwrap().purged);
            assert!(exists(
                tx,
                "SELECT EXISTS(SELECT 1 FROM episode_continuity_seeds WHERE agent_id=?1)",
                "a"
            )?);
            tx.execute_batch("DROP TRIGGER reject_domain_purge")?;
            Ok(())
        })?;
        purge_private_history(&db, "a", 1, Utc::now())?;
        assert_eq!(guards, fixed_delete_guards(&db)?);
    }
    Ok(())
}

#[test]
fn fixed_domain_delete_guard_schema_drift_rejects_without_partial_purge() -> Result<()> {
    for table in ["scheduling_domain_current", "task_domain_current"] {
        let (_dir, db) = legacy_fixture(true)?;
        fence(&db)?;
        settle_execution(&db, "a", 1, Utc::now())?;
        db.transaction(|tx| {
            tx.execute_batch(&format!(
                "CREATE TRIGGER future_fixed_delete BEFORE DELETE ON {table}
                     BEGIN SELECT RAISE(ABORT,'unknown-guard'); END;"
            ))?;
            Ok(())
        })?;
        let guards = fixed_delete_guards(&db)?;
        let own = private_rows(&db, "a")?;
        let foreign = private_rows(&db, "b")?;
        let error = purge_private_history(&db, "a", 1, Utc::now()).unwrap_err();
        assert!(format!("{error:#}").contains("deletion guard"), "{error:#}");
        assert_eq!(guards, fixed_delete_guards(&db)?, "{table}");
        assert_eq!(own, private_rows(&db, "a")?, "{table}");
        assert_eq!(foreign, private_rows(&db, "b")?, "{table}");
        db.transaction(|tx| {
            assert!(!proof_tx(tx, "a")?.unwrap().purged);
            Ok(())
        })?;
    }
    Ok(())
}

#[test]
fn unknown_seed_content_and_shared_command_history_fail_closed() -> Result<()> {
    for shared in [false, true] {
        let (_dir, db) = legacy_fixture(true)?;
        db.transaction(|tx| {
                if shared {
                    tx.execute(
                        "INSERT INTO input_mutation_receipts VALUES(
                         'shared','queue',1,?1,?1,?2,'now','{}','{}','now',?1)",
                        params![
                            "0".repeat(64),
                            r#"[{"agent_id":"a","identity_incarnation":1},{"agent_id":"b","identity_incarnation":1}]"#,
                        ],
                    )?;
                } else {
                    tx.execute_batch(
                        "CREATE TABLE future_seed_history(seed_id TEXT,body TEXT);
                         INSERT INTO future_seed_history
                         SELECT seed_id,'unknown seed content' FROM episode_continuity_seeds
                         WHERE agent_id='a';",
                    )?;
                }
                Ok(())
            })?;
        fence(&db)?;
        settle_execution(&db, "a", 1, Utc::now())?;
        let guards = fixed_delete_guards(&db)?;
        let before = snapshot(&db)?;
        let expected = if shared {
            "shared command history"
        } else {
            "unclassified deletion ownership in future_seed_history"
        };
        assert!(
            format!("{:#}", export_private_history(&db, "a", 1).unwrap_err()).contains(expected)
        );
        assert!(format!(
            "{:#}",
            purge_private_history(&db, "a", 1, Utc::now()).unwrap_err()
        )
        .contains(expected));
        assert_eq!(guards, fixed_delete_guards(&db)?);
        assert_eq!(before, snapshot(&db)?);
        db.transaction(|tx| {
            assert!(!proof_tx(tx, "a")?.unwrap().purged);
            Ok(())
        })?;
    }
    Ok(())
}

#[test]
fn export_is_read_only_and_contains_only_the_purge_owned_rows() -> Result<()> {
    let (_dir, db) = fixture()?;
    for agent in ["a", "b"] {
        db.external_triggers().ensure_default_for_agent(
            agent,
            CallbackDeliveryMode::WakeHint,
            Utc::now(),
            format!("ingress-{agent}-revoked"),
            format!("old-token-{agent}"),
        )?;
        let (active, revoked) = db.external_triggers().reset_default_for_agent(
            agent,
            CallbackDeliveryMode::WakeHint,
            Utc::now(),
            format!("ingress-{agent}-default"),
            format!("current-token-{agent}"),
        )?;
        assert_eq!(active.status, ExternalTriggerStatus::Active);
        assert_eq!(revoked.unwrap().status, ExternalTriggerStatus::Revoked);
        callback_message(&db, agent, &active.external_trigger_id)?;
        task(&db, agent, &format!("task-{agent}"), None)?;
        db.turn_records()
            .upsert(&TurnRecord::new(agent, format!("turn-{agent}"), 1))?;
        let mut brief = BriefRecord::new(agent, BriefKind::Result, agent, None, None);
        brief.id = format!("brief-{agent}");
        db.evidence().append_brief(&brief)?;
        db.transaction(|tx| {
                super::super::evidence::insert_audit_event_tx(
                    tx,
                    Some(agent),
                    &AuditEvent::legacy(
                        "callback_delivered",
                        serde_json::json!({
                            "agent_id": agent,
                            "external_trigger_id": active.external_trigger_id,
                        }),
                    ),
                )?;
                tx.execute(
                    "INSERT INTO timers(timer_id,agent_id,status,created_at,duration_ms,
                     updated_at,payload_json) VALUES (?1,?1,'completed','now',1,'now','{}')",
                    [agent],
                )?;
                tx.execute(
                    "INSERT INTO timer_wakes(timer_id,message_id,fire_count,status,created_at,updated_at)
                     VALUES (?1,?1,1,'incorporated','now','now')",
                    [agent],
                )?;
                tx.execute(
                    "INSERT INTO subagent_cleanup_failure_notices VALUES (?1,?2)",
                    params![agent, brief.id],
                )?;
                tx.execute(
                    "INSERT INTO subagent_cleanup_observations VALUES (?1,?1,'evidence',
                     'now','now',NULL,0,NULL)",
                    [agent],
                )?;
                tx.execute(
                    "INSERT INTO subagent_cleanup_outbox VALUES (?1,?1,'now','settled','{}','[]')",
                    [agent],
                )?;
                tx.execute(
                    "INSERT INTO workspace_occupancies VALUES (?1,'root','workspace',?1,
                     'read','now','now','{}')",
                    [agent],
                )?;
                tx.execute(
                    "INSERT INTO scheduler_protocol_command_conflict_attempts(
                     partition_kind,partition_key,command_kind,command_identity,
                     canonical_schema_version,existing_payload_hash,incoming_payload_hash,
                     conflict_kind,conflict_code,created_at)
                     VALUES ('agent',?1,'test',?1,1,'old','new','test','test','now')",
                    [agent],
                )?;
                tx.execute(
                    "INSERT INTO current_read_prune_tombstones
                     (agent_id,family,record_id,prune_revision)
                     VALUES (?1,'event',?2,8)",
                    params![agent, format!("pruned-event-{agent}")],
                )?;
                tx.execute(
                    "INSERT INTO input_evidence_prune_tombstones
                     (agent_id,identity_incarnation,family,record_id,prune_revision,related_turn_id)
                     VALUES (?1,1,'transcript',?2,3,?3)",
                    params![agent, format!("pruned-transcript-{agent}"), format!("turn-{agent}")],
                )?;
                tx.execute(
                    "INSERT INTO runtime_sequences (domain,scope_key,last_value)
                     VALUES ('input_evidence_birth',?1,5)",
                    [agent],
                )?;
                Ok(())
            })?;
    }
    memory(&db)?;
    let retained_triggers: Vec<_> = db
        .external_triggers()
        .latest_all()?
        .into_iter()
        .filter(|record| record.target_agent_id == "b")
        .collect();
    fence(&db)?;
    let before = snapshot(&db)?;
    let changes: i64 =
        db.transaction(|tx| Ok(tx.query_row("SELECT total_changes()", [], |row| row.get(0))?))?;
    let archive = export_private_history(&db, "a", 1)?;
    assert_eq!(archive["format"], "holon.agent-private-history.v1");
    assert_eq!(archive["agent_id"], "a");
    assert_eq!(archive["incarnation"], 1);
    let exported = archive["tables"].as_object().unwrap();
    for table in [
        "messages",
        "tasks",
        "memory_documents",
        "memory_documents_fts",
        "memory_documents_fts_rows",
        "timers",
        "audit_events",
    ] {
        assert_eq!(exported[table].as_array().unwrap().len(), 1, "{table}");
    }
    for &(table, _) in DEPENDENT_TABLES {
        assert_eq!(exported[table].as_array().unwrap().len(), 1, "{table}");
    }
    assert_eq!(
        exported["current_read_prune_tombstones"],
        serde_json::json!([{
            "agent_id": "a", "family": "event",
            "record_id": "pruned-event-a", "prune_revision": 8
        }])
    );
    assert_eq!(
        exported["input_evidence_prune_tombstones"],
        serde_json::json!([{
            "agent_id": "a", "identity_incarnation": 1, "family": "transcript",
            "record_id": "pruned-transcript-a", "prune_revision": 3, "related_turn_id": "turn-a"
        }])
    );
    assert_eq!(exported["runtime_sequences"][0]["scope_key"], "a");
    assert!(!exported.contains_key("input_evidence_ownership_audit"));
    for &table in RETAINED_TABLES {
        assert!(!exported.contains_key(table), "{table}");
    }
    assert_eq!(exported["messages"][0]["agent_id"], "a");
    let triggers = exported["external_triggers"].as_array().unwrap();
    assert_eq!(triggers.len(), 2);
    for status in ["active", "revoked"] {
        assert!(triggers
            .iter()
            .any(|row| row["target_agent_id"] == "a" && row["status"] == status));
    }
    assert_eq!(exported["memory_documents_fts"][0]["document_key"], "a");
    assert!(!serde_json::to_string(&archive)?.contains("private content of b"));
    assert!(!serde_json::to_string(&archive)?.contains("current-token-b"));
    assert!(!serde_json::to_string(&archive)?.contains("ingress-b-"));
    assert_eq!(archive, export_private_history(&db, "a", 1)?);
    assert_eq!(before, snapshot(&db)?);
    db.transaction(|tx| {
        let after: i64 = tx.query_row("SELECT total_changes()", [], |row| row.get(0))?;
        assert_eq!(changes, after);
        assert!(proof_tx(tx, "a")?.is_none());
        let original: String = tx.query_row(
            "SELECT payload_json FROM messages WHERE agent_id = 'a'",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(exported["messages"][0]["payload_json"], original);
        Ok(())
    })?;
    settle_execution(&db, "a", 1, Utc::now())?;
    purge_private_history(&db, "a", 1, Utc::now())?;
    let after = export_private_history(&db, "a", 1)?;
    for (table, rows) in after["tables"].as_object().unwrap() {
        assert!(rows.as_array().unwrap().is_empty(), "{table}");
    }
    assert_eq!(db.external_triggers().latest_all()?, retained_triggers);
    db.transaction(|tx| {
        assert!(!table_exists(tx, "input_evidence_ownership_audit")?);
        for table in [
            "current_read_prune_tombstones",
            "input_evidence_prune_tombstones",
        ] {
            let owners: String = tx.query_row(
                &format!("SELECT group_concat(agent_id) FROM {table}"),
                [],
                |row| row.get(0),
            )?;
            assert_eq!(owners, "b", "{table}");
        }
        for (table, value) in [("messages", "payload_json"), ("audit_events", "data_json")] {
            let payload: String = tx.query_row(
                &format!("SELECT {value} FROM {table} WHERE agent_id = 'b'"),
                [],
                |row| row.get(0),
            )?;
            assert!(payload.contains("ingress-b-default"), "{table}");
        }
        for &(table, predicate) in DEPENDENT_TABLES {
            assert!(
                exists(
                    tx,
                    &format!(
                        "SELECT EXISTS(SELECT 1 FROM {} WHERE {predicate})",
                        quoted(table)
                    ),
                    "b"
                )?,
                "{table}"
            );
        }
        Ok(())
    })
}

#[test]
fn external_trigger_ownership_and_unknown_schema_still_fail_closed() -> Result<()> {
    for case in ["payload", "unknown"] {
        let (_dir, db) = fixture()?;
        db.external_triggers().ensure_default_for_agent(
            "a",
            CallbackDeliveryMode::WakeHint,
            Utc::now(),
            "ingress-a".into(),
            "token-a".into(),
        )?;
        db.transaction(|tx| {
                if case == "payload" {
                    tx.execute("UPDATE external_triggers SET payload_json = json_set(payload_json,'$.target_agent_id','b')", [])?;
                } else {
                    tx.execute_batch("CREATE TABLE unclassified_trigger_history(target_agent_id TEXT,external_trigger_id TEXT);
                        INSERT INTO unclassified_trigger_history VALUES ('a','ingress-a');")?;
                }
                Ok(())
            })?;
        fence(&db)?;
        settle_execution(&db, "a", 1, Utc::now())?;
        let before = snapshot(&db)?;
        assert!(export_private_history(&db, "a", 1).is_err());
        assert!(purge_private_history(&db, "a", 1, Utc::now()).is_err());
        assert_eq!(before, snapshot(&db)?);
    }
    Ok(())
}

#[test]
fn settlement_recovery_gate_is_read_only_and_requires_fenced_current_proof() -> Result<()> {
    for case in [
        "active",
        "missing",
        "unsettled",
        "stale",
        "open",
        "settled",
        "purged",
    ] {
        let (_dir, db) = fixture()?;
        db.turn_records()
            .upsert(&TurnRecord::new("a", "turn-a", 1))?;
        if case != "active" {
            fence(&db)?;
            if case != "missing" {
                settle_execution(&db, "a", 1, Utc::now())?;
            }
        }
        db.transaction(|tx| {
            match case {
                "unsettled" | "stale" => {
                    let (key, value) = if case == "unsettled" {
                        ("$.settled", "false")
                    } else {
                        ("$.incarnation", "2")
                    };
                    tx.execute(
                        "UPDATE runtime_metadata SET value = json_set(value,?2,json(?3))
                             WHERE key = ?1",
                        params![proof_key("a"), key, value],
                    )?;
                }
                "open" => {
                    tx.execute(
                        "UPDATE turn_records SET terminal_kind = NULL WHERE agent_id = 'a'",
                        [],
                    )?;
                }
                _ => {}
            }
            Ok(())
        })?;
        if case == "purged" {
            purge_private_history(&db, "a", 1, Utc::now())?;
        }
        let checkpoint = || -> Result<_> {
            let history = snapshot(&db)?;
            db.transaction(|tx| {
                let proof = proof_tx(tx, "a")?.map(serde_json::to_value).transpose()?;
                let changes: i64 = tx.query_row("SELECT total_changes()", [], |row| row.get(0))?;
                Ok((history.clone(), proof, changes))
            })
        };
        let before = checkpoint()?;
        let result = assert_execution_settled(&db, "a");
        assert_eq!(
            result.is_ok(),
            matches!(case, "settled" | "purged"),
            "{case}"
        );
        if case == "open" {
            assert!(result
                .unwrap_err()
                .to_string()
                .contains("unsettled deletion execution in turn_records"));
        }
        assert_eq!(before, checkpoint()?, "{case}");
    }
    Ok(())
}

#[test]
fn export_fences_identity_and_refuses_unknown_or_disagreeing_ownership() -> Result<()> {
    let (_dir, db) = fixture()?;
    message(&db, "a", "message-a")?;
    assert!(export_private_history(&db, "a", 1).is_err());
    fence(&db)?;
    assert!(export_private_history(&db, "a", 2).is_err());
    assert!(export_private_history(&db, "missing", 1).is_err());
    db.transaction(|tx| {
        tx.execute(
            "UPDATE messages SET payload_json = json_set(payload_json,'$.agent_id','b')
                 WHERE agent_id = 'a'",
            [],
        )?;
        Ok(())
    })?;
    assert!(export_private_history(&db, "a", 1)
        .unwrap_err()
        .to_string()
        .contains("ownership index mismatch"));
    db.transaction(|tx| {
        tx.execute(
            "UPDATE messages SET payload_json = json_set(payload_json,'$.agent_id','a')
                 WHERE agent_id = 'a'",
            [],
        )?;
        tx.execute_batch(
            "CREATE TABLE unclassified_archive_history(agent_id TEXT,payload TEXT);
                 INSERT INTO unclassified_archive_history VALUES ('a','private');",
        )?;
        Ok(())
    })?;
    assert!(export_private_history(&db, "a", 1)
        .unwrap_err()
        .to_string()
        .contains("unclassified deletion ownership"));
    Ok(())
}

#[test]
fn export_preserves_sqlite_cell_types_and_rejects_non_finite_numbers() -> Result<()> {
    let (_dir, db) = fixture()?;
    memory(&db)?;
    fence(&db)?;
    db.transaction(|tx| {
        tx.execute_batch(
            "ALTER TABLE memory_documents ADD COLUMN blob_value BLOB;
                 ALTER TABLE memory_documents ADD COLUMN integer_value INTEGER;
                 ALTER TABLE memory_documents ADD COLUMN real_value REAL;
                 ALTER TABLE memory_documents ADD COLUMN null_value TEXT;
                 UPDATE memory_documents SET blob_value = x'00ff',
                    integer_value = 9223372036854775807,real_value = 1.25 WHERE agent_id = 'a';",
        )?;
        Ok(())
    })?;
    let archive = export_private_history(&db, "a", 1)?;
    let row = &archive["tables"]["memory_documents"][0];
    assert_eq!(
        row["blob_value"],
        serde_json::json!({"$sqlite_blob":[0,255]})
    );
    assert_eq!(row["integer_value"], serde_json::json!(i64::MAX));
    assert_eq!(row["real_value"], serde_json::json!(1.25));
    assert!(row["null_value"].is_null());
    db.transaction(|tx| {
        tx.execute(
            "UPDATE memory_documents SET real_value = ?1 WHERE agent_id = 'a'",
            [f64::INFINITY],
        )?;
        Ok(())
    })?;
    assert!(export_private_history(&db, "a", 1)
        .unwrap_err()
        .to_string()
        .contains("non-finite SQLite number"));
    Ok(())
}

#[test]
fn settlement_is_terminal_safe_typed_and_idempotent() -> Result<()> {
    let (_dir, db) = fixture()?;
    message(&db, "a", "message-a")?;
    attempt(&db)?;
    let mut completed = TurnRecord::new("a", "turn-completed", 1);
    completed.terminal = Some(TurnTerminalSummary {
        kind: TurnTerminalKind::Completed,
        reason: None,
        no_brief_reason: None,
        completed_at: Utc::now(),
        duration_ms: 15,
    });
    db.turn_records().upsert(&completed)?;
    db.turn_records()
        .upsert(&TurnRecord::new("a", "turn-open", 2))?;
    db.turn_records()
        .upsert(&TurnRecord::new("a", "turn-brief", 3))?;
    let mut brief = BriefRecord::new("a", BriefKind::Result, "existing result", None, None);
    brief.turn_id = Some("turn-brief".into());
    brief.turn_index = Some(3);
    db.evidence().append_brief(&brief)?;
    for (n, status) in [
        QueueEntryStatus::Queued,
        QueueEntryStatus::Dequeued,
        QueueEntryStatus::Interrupted,
        QueueEntryStatus::Processed,
        QueueEntryStatus::Aborted,
        QueueEntryStatus::Quarantined,
    ]
    .into_iter()
    .enumerate()
    {
        let now = Utc::now();
        db.queue_entries().upsert(&QueueEntryRecord {
            message_id: format!("queue-{n}"),
            agent_id: "a".into(),
            priority: Priority::Normal,
            status,
            created_at: now,
            updated_at: now,
        })?;
    }
    fence(&db)?;
    let mut job = db.agent_deletions().latest_for_agent("a")?.unwrap();
    job.mode = crate::types::AgentDeletionMode::ParentCleanup;
    db.agent_deletions().update(&job)?;
    settle_execution(&db, "a", 1, Utc::now())?;
    db.transaction(|tx| {
        let turns = payloads::<TurnRecord>(tx, "turn_records", "a")?;
        assert_eq!(
            turns
                .iter()
                .find(|t| t.turn_id == "turn-completed")
                .unwrap(),
            &completed
        );
        let terminal = turns
            .iter()
            .find(|t| t.turn_id == "turn-open")
            .unwrap()
            .terminal
            .as_ref()
            .unwrap();
        assert_eq!(terminal.kind, TurnTerminalKind::Interrupted);
        assert_eq!(
            terminal.no_brief_reason,
            Some(TurnNoBriefReason::Interrupted)
        );
        assert!(turns
            .iter()
            .find(|t| t.turn_id == "turn-brief")
            .unwrap()
            .terminal
            .as_ref()
            .unwrap()
            .no_brief_reason
            .is_none());
        let queues = payloads::<QueueEntryRecord>(tx, "queue_entries", "a")?;
        assert_eq!(
            queues
                .iter()
                .filter(|q| q.status == QueueEntryStatus::Aborted)
                .count(),
            4
        );
        assert_eq!(
            load_state_unchecked_tx(tx, "a")?.attempts["attempt-a"].state,
            ExecutionAttemptState::Interrupted
        );
        assert!(exists(
            tx,
            "SELECT EXISTS(SELECT 1 FROM conversation_turn_revisions
                      WHERE agent_id = ?1 AND turn_id = 'turn-open' AND result_settled = 1)",
            "a"
        )?);
        Ok(())
    })?;
    let before = snapshot(&db)?;
    settle_execution(&db, "a", 1, Utc::now())?;
    assert_eq!(snapshot(&db)?, before);
    Ok(())
}

#[test]
fn settlement_failure_rolls_back_wait_operation_attempt_turn_and_proof() -> Result<()> {
    let (_dir, db) = fixture()?;
    attempt(&db)?;
    db.turn_records()
        .upsert(&TurnRecord::new("a", "turn-open", 1))?;
    let now = Utc::now();
    db.wait_conditions().upsert(&WaitConditionRecord {
        id: "rollback-wait".into(),
        agent_id: "a".into(),
        work_item_id: None,
        status: WaitConditionStatus::Active,
        kind: crate::types::WaitConditionKind::External,
        source: None,
        subject_ref: None,
        waiting_for: "external".into(),
        wake_sources: Vec::new(),
        continuation: None,
        created_at: now,
        updated_at: now,
        expires_at: None,
        resolved_at: None,
        cancelled_at: None,
        turn_id: Some("turn-open".into()),
        trigger_message_id: None,
        triggered_at: None,
    })?;
    fence(&db)?;
    let before = snapshot(&db)?;
    db.transaction(|tx| {
        tx.execute_batch(
            "CREATE TRIGGER fail_settlement BEFORE UPDATE ON turn_records
                              BEGIN SELECT RAISE(ABORT,'injected settlement failure'); END;",
        )?;
        Ok(())
    })?;
    let error = settle_execution(&db, "a", 1, Utc::now()).unwrap_err();
    assert!(format!("{error:#}").contains("injected settlement failure"));
    assert_eq!(snapshot(&db)?, before);
    db.transaction(|tx| {
        assert!(proof_tx(tx, "a")?.is_none());
        Ok(())
    })
}

#[test]
fn purge_clears_private_sources_and_shared_projections_by_owner() -> Result<()> {
    let (_dir, db) = fixture()?;
    for agent in ["a", "b"] {
        message(&db, agent, &format!("message-{agent}"))?;
        task(&db, agent, &format!("task-{agent}"), None)?;
        history_event(&db, agent)?;
    }
    memory(&db)?;
    let foreign_before = private_rows(&db, "b")?;
    fence(&db)?;
    settle_execution(&db, "a", 1, Utc::now())?;
    purge_private_history(&db, "a", 1, Utc::now())?;
    assert_eq!(private_rows(&db, "b")?, foreign_before);
    db.transaction(|tx| {
        assert_private_history_cleared_tx(tx, "a")?;
        assert!(exists(
            tx,
            "SELECT EXISTS(SELECT 1 FROM audit_events WHERE agent_id = ?1)",
            "b"
        )?);
        assert_eq!(identity_tx(tx, "a")?.incarnation, 1);
        for table in ["memory_documents_fts", "memory_documents_fts_rows"] {
            let count: i64 = tx.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                row.get(0)
            })?;
            assert_eq!(count, 1);
            assert!(exists(
                tx,
                &format!("SELECT EXISTS(SELECT 1 FROM {table} WHERE document_key = ?1)"),
                "b"
            )?);
        }
        assert!(exists(
            tx,
            "SELECT EXISTS(SELECT 1 FROM runtime_index_outbox WHERE agent_id = ?1)",
            "b"
        )?);
        assert!(exists(
            tx,
            "SELECT EXISTS(SELECT 1 FROM messages WHERE agent_id = ?1)",
            "b"
        )?);
        assert!(exists(
            tx,
            "SELECT EXISTS(SELECT 1 FROM tasks WHERE owner_agent_id = ?1)",
            "b"
        )?);
        let proof: String = tx.query_row(
            "SELECT value FROM runtime_metadata WHERE key = ?1",
            [proof_key("a")],
            |row| row.get(0),
        )?;
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&proof)?,
            serde_json::json!({"incarnation":1,"settled":true,"purged":true})
        );
        Ok(())
    })?;
    purge_private_history(&db, "a", 1, Utc::now())?;
    settle_execution(&db, "a", 1, Utc::now())
}

#[test]
fn retained_usage_ledger_rows_do_not_block_agent_deletion() -> Result<()> {
    use holon_storage::usage::{UsageAttemptOutcome, UsageAttemptRecord};

    let (_dir, db) = fixture()?;
    db.append_usage_attempts(&[UsageAttemptRecord {
        attempt_id: "attempt-a".into(),
        agent_id: "a".into(),
        turn_id: Some("turn-a".into()),
        work_item_id: None,
        task_id: None,
        round_index: Some(0),
        attempt_index: 1,
        started_at: Utc::now(),
        provider: "opencode-go".into(),
        endpoint: "default".into(),
        model_id: "kimi-k2".into(),
        model_ref: "opencode-go@default/kimi-k2".into(),
        transport: None,
        service_tier: None,
        outcome: UsageAttemptOutcome::FailedTerminal,
        failure_category: Some("server_error".into()),
        token_usage: None,
        trace_id: None,
        span_id: None,
    }])?;
    fence(&db)?;
    settle_execution(&db, "a", 1, Utc::now())?;
    purge_private_history(&db, "a", 1, Utc::now())?;
    db.transaction(|tx| {
        assert_private_history_cleared_tx(tx, "a")?;
        assert!(exists(
            tx,
            "SELECT EXISTS(SELECT 1 FROM usage_attempts WHERE agent_id = ?1)",
            "a"
        )?);
        Ok(())
    })
}

#[test]
fn purge_fault_rolls_back_sources_fts_and_proof() -> Result<()> {
    let (_dir, db) = fixture()?;
    message(&db, "a", "message-a")?;
    history_event(&db, "a")?;
    memory(&db)?;
    db.turn_records()
        .upsert(&TurnRecord::new("a", "operation-turn", 1))?;
    fence(&db)?;
    settle_execution(&db, "a", 1, Utc::now())?;
    let before = private_rows(&db, "a")?;
    db.transaction(|tx| {
        tx.execute_batch(
            "CREATE TRIGGER fail_purge BEFORE DELETE ON messages
                              BEGIN SELECT RAISE(ABORT,'injected purge failure'); END;",
        )?;
        Ok(())
    })?;
    let error = purge_private_history(&db, "a", 1, Utc::now()).unwrap_err();
    assert!(format!("{error:#}").contains("injected purge failure"));
    assert_eq!(private_rows(&db, "a")?, before);
    db.transaction(|tx| {
        assert!(!proof_tx(tx, "a")?.unwrap().purged);
        assert!(exists(
            tx,
            "SELECT EXISTS(SELECT 1 FROM audit_events WHERE agent_id = ?1)",
            "a"
        )?);
        assert!(exists(
            tx,
            "SELECT EXISTS(SELECT 1 FROM messages WHERE agent_id = ?1)",
            "a"
        )?);
        assert!(exists(
            tx,
            "SELECT EXISTS(SELECT 1 FROM memory_documents WHERE agent_id = ?1)",
            "a"
        )?);
        assert!(exists(
            tx,
            "SELECT EXISTS(SELECT 1 FROM memory_documents_fts WHERE document_key = ?1)",
            "a"
        )?);
        Ok(())
    })
}

#[test]
fn deletion_ignores_dropped_or_residual_history_ack_storage() -> Result<()> {
    for retain_legacy_table in [false, true] {
        let (dir, db) = fixture()?;
        db.connection()?.execute_batch(
            "CREATE TABLE event_history_acks (
                   agent_id TEXT NOT NULL,
                   identity_incarnation INTEGER NOT NULL CHECK(identity_incarnation > 0),
                   audit_event_id TEXT NOT NULL CHECK(length(CAST(audit_event_id AS BLOB)) > 0),
                   event_seq INTEGER NOT NULL CHECK(event_seq > 0),
                   content_digest TEXT NOT NULL CHECK(length(content_digest) = 64),
                   PRIMARY KEY(agent_id, identity_incarnation, audit_event_id));
                 CREATE INDEX event_history_ack_address ON event_history_acks(audit_event_id);
                 INSERT INTO event_history_acks VALUES
                   ('a', 1, 'retired-ack', 1, hex(zeroblob(32)));
                 CREATE TRIGGER retired_ack_insert BEFORE INSERT ON event_history_acks
                   BEGIN SELECT RAISE(ABORT, 'retired history ACK insert'); END;
                 CREATE TRIGGER retired_ack_update BEFORE UPDATE ON event_history_acks
                   BEGIN SELECT RAISE(ABORT, 'retired history ACK update'); END;
                 CREATE TRIGGER retired_ack_delete BEFORE DELETE ON event_history_acks
                   BEGIN SELECT RAISE(ABORT, 'retired history ACK delete'); END;",
        )?;
        if !retain_legacy_table {
            db.connection()?
                .execute_batch("DROP TABLE event_history_acks;")?;
        }
        drop(db);

        let db = RuntimeDb::open_and_migrate(
            dir.path().join("runtime.sqlite"),
            dir.path().join("runtime.lock"),
        )?;
        history_event(&db, "a")?;
        fence(&db)?;
        let job = db.agent_deletions().latest_for_agent("a")?.unwrap();
        settle_execution(&db, "a", 1, Utc::now())?;
        handoff::transfer_fixture(&db, &job)?;
        purge_private_history(&db, "a", 1, Utc::now())?;
        assert_private_history_cleared(&db, "a")?;

        message(&db, "a", "late-private-residue")?;
        assert!(assert_private_history_cleared(&db, "a").is_err());
        assert!(db.agent_deletions().finalize(&job).is_err());
        purge_private_history(&db, "a", 1, Utc::now())?;
        let (deleted, _) = db.agent_deletions().finalize(&job)?;
        assert_eq!(deleted.status, AgentRegistryStatus::Deleted);
        assert_private_history_cleared(&db, "a")?;
        if retain_legacy_table {
            let count: usize = db.connection()?.query_row(
                "SELECT COUNT(*) FROM event_history_acks",
                [],
                |row| row.get(0),
            )?;
            assert_eq!(count, 1, "retired ACK rows must remain untouched");
        } else {
            let count: usize = db.connection()?.query_row(
                "SELECT COUNT(*) FROM sqlite_master
                     WHERE name IN ('event_history_acks', 'event_history_ack_address')",
                [],
                |row| row.get(0),
            )?;
            assert_eq!(count, 0);
        }
    }
    Ok(())
}

#[test]
fn foreign_history_is_preserved_without_pinning_private_rows() -> Result<()> {
    let (_dir, db) = fixture()?;
    message(&db, "a", "message-a")?;
    task(&db, "a", "task-a", None)?;
    task(
        &db,
        "b",
        "task-b",
        Some(serde_json::json!({
            "result_consumer":{"task_id":"task-a"},
            "source_message_id":"message-a",
            "nested":{"unknown_reference":"message-a"}
        })),
    )?;
    callback_message(&db, "b", "message-a")?;
    db.transaction(|tx| {
        // A malformed historical tool payload must not even be parsed by deletion.
        tx.execute(
            "INSERT INTO tool_executions(evidence_id,agent_id,created_at,kind,payload_json)
                VALUES ('foreign-tool','b','now','Inspect','not-json')",
            [],
        )?;
        super::super::evidence::insert_audit_event_tx(
            tx,
            Some("b"),
            &AuditEvent::legacy(
                "historical_reference",
                serde_json::json!({"task_id":"task-a"}),
            ),
        )?;
        Ok(())
    })?;
    let foreign = db.tasks().latest("task-b")?.unwrap();
    fence(&db)?;
    settle_execution(&db, "a", 1, Utc::now())?;
    export_private_history(&db, "a", 1)?;
    purge_private_history(&db, "a", 1, Utc::now())?;
    assert!(db.tasks().latest("task-a")?.is_none());
    assert_eq!(db.tasks().latest("task-b")?, Some(foreign));
    db.with_read(|connection| {
        let tool: String = connection.query_row(
            "SELECT payload_json FROM tool_executions WHERE evidence_id='foreign-tool'",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(tool, "not-json");
        Ok(())
    })
}

#[test]
fn active_or_replacement_incarnation_cannot_be_cleaned() -> Result<()> {
    let (_dir, db) = fixture()?;
    assert!(settle_execution(&db, "a", 1, Utc::now()).is_err());
    assert!(purge_private_history(&db, "a", 1, Utc::now()).is_err());
    fence(&db)?;
    assert!(settle_execution(&db, "a", 2, Utc::now()).is_err());
    settle_execution(&db, "a", 1, Utc::now())?;
    purge_private_history(&db, "a", 1, Utc::now())?;
    db.transaction(|tx| {
        let mut identity = identity_tx(tx, "a")?;
        identity.incarnation = 2;
        identity.status = AgentRegistryStatus::Active;
        tx.execute(
            "UPDATE agent_identities SET status = 'active',payload_json = ?1
                        WHERE agent_id = 'a'",
            [serde_json::to_string(&identity)?],
        )?;
        Ok(())
    })?;
    message(&db, "a", "replacement-message")?;
    for incarnation in [1, 2] {
        assert!(settle_execution(&db, "a", incarnation, Utc::now()).is_err());
        assert!(purge_private_history(&db, "a", incarnation, Utc::now()).is_err());
    }
    assert!(db
        .transaction(|tx| assert_private_history_cleared_tx(tx, "a"))
        .is_err());
    Ok(())
}

#[test]
fn completed_legacy_job_and_late_history_are_not_cleanup_proof() -> Result<()> {
    let (_dir, db) = fixture()?;
    message(&db, "a", "old-message")?;
    fence(&db)?;
    let mut job = db.agent_deletions().latest_for_agent("a")?.unwrap();
    // Persist the pre-proof terminal shape directly: new finalization
    // correctly refuses to manufacture this legacy residue.
    job.status = crate::types::AgentDeletionStatus::Completed;
    job.phase = crate::types::AgentDeletionPhase::Finalize;
    job.completed_at = Some(Utc::now());
    job.updated_at = job.completed_at.unwrap();
    db.agent_deletions().update(&job)?;
    let before = snapshot(&db)?;
    assert!(assert_private_history_cleared(&db, "a").is_err());
    assert_eq!(before, snapshot(&db)?);
    settle_execution(&db, "a", 1, Utc::now())?;
    purge_private_history(&db, "a", 1, Utc::now())?;
    assert_private_history_cleared(&db, "a")?;
    message(&db, "a", "late-stale-message")?;
    let before = snapshot(&db)?;
    assert!(assert_private_history_cleared(&db, "a").is_err());
    assert_eq!(before, snapshot(&db)?);
    Ok(())
}

#[test]
fn unknown_owner_schema_fails_closed() -> Result<()> {
    let (_dir, db) = fixture()?;
    db.transaction(|tx| {
            tx.execute_batch("CREATE TABLE future_private_history(agent_id TEXT,body TEXT);
                              INSERT INTO future_private_history VALUES ('a','unknown private body');
                              INSERT INTO future_private_history VALUES ('b','other body');")?;
            Ok(())
        })?;
    fence(&db)?;
    settle_execution(&db, "a", 1, Utc::now())?;
    assert!(purge_private_history(&db, "a", 1, Utc::now())
        .unwrap_err()
        .to_string()
        .contains("unclassified deletion ownership"));
    db.transaction(|tx| {
        let count: i64 =
            tx.query_row("SELECT COUNT(*) FROM future_private_history", [], |row| {
                row.get(0)
            })?;
        assert_eq!(count, 2);
        Ok(())
    })
}

#[test]
fn legacy_activation_and_result_claim_settle_without_rewriting_terminal_evidence() -> Result<()> {
    let (_dir, db) = fixture()?;
    let now = Utc::now();
    let command: AdmitActivationCommand = serde_json::from_value(serde_json::json!({
        "authority_id":"authority-a",
        "expected_scheduling_generation":1,
        "expected_dispatch_revision":0,
        "activation":{
            "id":"activation-a","agent_id":"a","state":"running",
            "cause":{"kind":"operator_input","message_id":"message-a","resume":null},
            "binding":{"kind":"work_item","work_item_id":"legacy-work"},
            "priority":"normal","preemption":"allow_operator_interjection",
            "source_revision":1,"idempotency_key":"legacy-input-a",
            "provenance":{"origin":"operator","trust":"operator_instruction",
                "source_id":"message-a","correlation_id":null,"causation_id":null}
        }
    }))?;
    let claim: super::super::task_result_settlement::TaskResultSettlementRecord =
        serde_json::from_value(serde_json::json!({
            "result_identity":"result-a","agent_id":"a","task_id":"task-a",
            "message_id":"result-message","work_item_id":null,"rejoin_generation":1,
            "parent_turn_id":"turn-open","task_status":"completed",
            "state":"caller_admitted","activation_id":"activation-a","disposition":null,
            "created_at":now,"updated_at":now,"admitted_at":now,"settled_at":null
        }))?;
    db.transaction(|tx| {
            tx.execute(
                "INSERT INTO scheduler_activations(
                    agent_id,activation_id,authority_id,owner_kind,owner_id,work_item_id,
                    admitted_generation,admission_kind,lifecycle_state,idempotency_key,
                    payload_json,created_at,updated_at)
                 VALUES ('a','activation-a','authority-a','work_item','legacy-work','legacy-work',
                         1,'scheduling','running','legacy-input-a',?1,?2,?2)",
                params![serde_json::to_string(&command)?,now.to_rfc3339()],
            )?;
            tx.execute(
                "INSERT INTO task_result_settlements(
                    result_identity,agent_id,task_id,message_id,rejoin_generation,
                    parent_turn_id,state,activation_id,created_at,updated_at,admitted_at,payload_json)
                 VALUES ('result-a','a','task-a','result-message',1,'turn-open','caller_admitted',
                         'activation-a',?1,?1,?1,?2)",
                params![now.to_rfc3339(),serde_json::to_string(&claim)?],
            )?;
            Ok(())
        })?;
    fence(&db)?;
    settle_execution(&db, "a", 1, Utc::now())?;
    db.transaction(|tx| {
        let commands = payloads::<AdmitActivationCommand>(tx, "scheduler_activations", "a")?;
        assert_eq!(
            commands[0].activation.state,
            ActivationLifecycleState::Cancelled
        );
        assert_eq!(commands[0].activation.cause, command.activation.cause);
        let claims = payloads::<super::super::task_result_settlement::TaskResultSettlementRecord>(
            tx,
            "task_result_settlements",
            "a",
        )?;
        assert_eq!(
            claims[0].state,
            super::super::task_result_settlement::TaskResultSettlementState::Settled
        );
        assert_eq!(
            claims[0].disposition,
            Some(TaskResultSettlementDisposition::OwnerClosed)
        );
        Ok(())
    })?;
    let before = snapshot(&db)?;
    settle_execution(&db, "a", 1, Utc::now())?;
    assert_eq!(snapshot(&db)?, before);
    purge_private_history(&db, "a", 1, Utc::now())
}

#[test]
fn canonical_lineage_and_other_agents_history_survive_purge() -> Result<()> {
    let (_dir, db) = fixture()?;
    let lineage = crate::types::AgentLineageRecord {
        child_agent_id: "b".into(),
        parent_agent_id: "a".into(),
        creation_cause: crate::types::AgentLineageCreationCause::CreateAgent,
        revision: 1,
        created_at: Utc::now(),
    };
    db.agent_canonical_relations().upsert_lineage(&lineage)?;
    message(&db, "b", "parent-owned-history")?;
    fence(&db)?;
    settle_execution(&db, "a", 1, Utc::now())?;
    purge_private_history(&db, "a", 1, Utc::now())?;
    db.transaction(|tx| {
        let payload: String = tx.query_row(
            "SELECT payload_json FROM agent_lineages WHERE child_agent_id = 'b'",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(
            serde_json::from_str::<crate::types::AgentLineageRecord>(&payload)?,
            lineage
        );
        assert!(exists(
            tx,
            "SELECT EXISTS(SELECT 1 FROM messages WHERE agent_id = ?1)",
            "b"
        )?);
        Ok(())
    })
}

#[test]
fn payload_ownership_disagreement_and_live_resources_fail_closed() -> Result<()> {
    let (_dir, db) = fixture()?;
    message(&db, "a", "message-a")?;
    fence(&db)?;
    settle_execution(&db, "a", 1, Utc::now())?;
    db.transaction(|tx| {
        tx.execute(
            "UPDATE messages SET payload_json = json_set(payload_json,'$.agent_id','b')
                 WHERE agent_id = 'a'",
            [],
        )?;
        Ok(())
    })?;
    assert!(purge_private_history(&db, "a", 1, Utc::now())
        .unwrap_err()
        .to_string()
        .contains("ownership index mismatch"));
    db.transaction(|tx| {
        tx.execute(
            "UPDATE messages SET payload_json = json_set(payload_json,'$.agent_id','a')
                 WHERE agent_id = 'a'",
            [],
        )?;
        Ok(())
    })?;
    let now = Utc::now();
    let task = TaskRecord {
        id: "live-task".into(),
        agent_id: "a".into(),
        kind: TaskKind::CommandTask,
        status: TaskStatus::Running,
        created_at: now,
        updated_at: now,
        parent_message_id: None,
        work_item_id: None,
        summary: None,
        detail: None,
        recovery: None,
    };
    assert!(db
        .tasks()
        .upsert(&task)
        .unwrap_err()
        .to_string()
        .contains("agent_cleanup_fenced"));
    // Simulate pre-existing inconsistent storage without bypassing admission in production.
    db.transaction(|tx| holon_storage::task::write_task_row_tx(tx, &task))?;
    assert!(purge_private_history(&db, "a", 1, Utc::now())
        .unwrap_err()
        .to_string()
        .contains("live resources"));
    Ok(())
}

#[test]
fn purge_requires_settlement_but_does_not_audit_unrelated_search_orphans() -> Result<()> {
    let (_dir, db) = fixture()?;
    memory(&db)?;
    fence(&db)?;
    assert!(purge_private_history(&db, "a", 1, Utc::now()).is_err());
    settle_execution(&db, "a", 1, Utc::now())?;
    db.transaction(|tx| {
        tx.execute(
            "INSERT INTO memory_documents_fts(document_key,body) VALUES ('orphan','unknown')",
            [],
        )?;
        Ok(())
    })?;
    purge_private_history(&db, "a", 1, Utc::now())?;
    db.transaction(|tx| {
        let count: i64 = tx.query_row(
            "SELECT COUNT(*) FROM memory_documents_fts WHERE document_key='orphan'",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(
            count, 1,
            "unattributed search residue belongs to index repair"
        );
        Ok(())
    })?;
    Ok(())
}
