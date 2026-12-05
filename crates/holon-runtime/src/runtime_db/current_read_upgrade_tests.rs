use super::*;
use crate::{
    runtime_db::{
        evidence::{
            append_audit_event_tx, append_message_tx, upsert_agent_identity_tx,
            upsert_agent_state_tx,
        },
        migrations::{apply_migration, ensure_migration_table, Migration, MIGRATIONS},
        repositories::upsert_queue_entry_tx,
    },
    types::{
        AgentKind, AgentOwnership, AgentProfilePreset, AgentState, AgentVisibility, AuditEvent,
        AuthorityClass, MessageBody, MessageKind, MessageOrigin, Priority,
    },
};

const AGENT: &str = "current-upgrade";

fn migrate_to(connection: &mut Connection, version: i64) -> Result<()> {
    for migration in MIGRATIONS
        .iter()
        .filter(|migration| migration.version <= version)
    {
        apply_migration(connection, migration)?;
    }
    Ok(())
}

fn current_migration() -> &'static Migration {
    MIGRATIONS
        .iter()
        .find(|migration| migration.name == "canonical_current_read_ownership")
        .unwrap()
}

fn episode_migration_version() -> i64 {
    MIGRATIONS
        .iter()
        .find(|migration| migration.name == "explicit_episode_continuity")
        .unwrap()
        .version
}

fn freeze_episode_cut(connection: &mut Connection) -> Result<()> {
    migrate_to(connection, episode_migration_version())?;
    let roots: String = connection.query_row(
        "SELECT roots_json FROM episode_continuity_seeds WHERE agent_id=?1",
        [AGENT],
        |row| row.get(0),
    )?;
    let roots: EpisodeContinuityRoots = serde_json::from_str(&roots)?;
    assert!(roots.record_digests.contains_key("queue:source-00"));
    assert!(roots.record_digests.contains_key("message:source-00"));
    Ok(())
}

fn legacy(count: usize) -> Result<(Connection, Vec<MessageEnvelope>)> {
    let mut connection = Connection::open_in_memory()?;
    ensure_migration_table(&connection)?;
    migrate_to(&mut connection, 81)?;
    let tx = connection.transaction()?;
    upsert_agent_identity_tx(
        &tx,
        &AgentIdentityRecord::new(
            AGENT,
            AgentKind::Named,
            AgentVisibility::Public,
            AgentOwnership::SelfOwned,
            AgentProfilePreset::PublicNamed,
            None,
            None,
        ),
    )?;
    let mut state = AgentState::new(AGENT);
    state.pending = count;
    upsert_agent_state_tx(&tx, &state)?;
    tx.execute(
        "INSERT INTO runtime_metadata(key,value,created_at,updated_at)
         VALUES('event_log_epoch',?1,?2,?2)",
        params![crate::ids::event_log_epoch_id(), "2026-10-01T00:00:00Z"],
    )?;
    for domain in ["context_episode_anchors", "turn_records", "evidence"] {
        tx.execute(
            "INSERT INTO storage_domains(domain,schema_version,import_status,canonical_source,updated_at)
             VALUES(?1,1,'complete','db','2026-10-01T00:00:00Z')",
            [domain],
        )?;
    }
    let mut messages = Vec::new();
    for index in 0..count {
        let mut message = MessageEnvelope::new(
            AGENT,
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: None,
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: "original".into(),
            },
        );
        message.id = format!("source-{index:02}");
        message.normalize_admission_fields();
        let message = append_message_tx(&tx, &message)?.0;
        upsert_queue_entry_tx(
            &tx,
            &QueueEntryRecord {
                message_id: message.id.clone(),
                agent_id: AGENT.into(),
                priority: message.priority.clone(),
                status: QueueEntryStatus::Queued,
                created_at: message.created_at,
                updated_at: message.created_at,
            },
        )?;
        messages.push(message);
    }
    append_audit_event_tx(
        &tx,
        Some(AGENT),
        &AuditEvent::legacy("old-event", serde_json::json!({})),
    )?;
    tx.commit()?;
    Ok((connection, messages))
}

fn queue_version(connection: &Connection, id: &str) -> Result<(Option<i64>, Option<i64>)> {
    Ok(connection.query_row(
        "SELECT identity_incarnation,current_read_revision FROM queue_entries WHERE message_id=?1",
        [id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?)
}

#[test]
fn current_upgrade_keeps_the_fixed_cut_without_legacy_shadow_writes() -> Result<()> {
    let (mut connection, _) = legacy(3)?;
    freeze_episode_cut(&mut connection)?;
    // Persist InputEvidence's own original capture before corrupting an independent Queue.
    migrate_to(&mut connection, 102)?;
    connection.execute_batch(
        "UPDATE queue_entries SET priority='background' WHERE message_id='source-01';
         DELETE FROM queue_entries WHERE message_id='source-02';
         INSERT INTO queue_entries(message_id,agent_id,priority,status,created_at,updated_at,payload_json)
         SELECT 'late-queue',agent_id,priority,status,created_at,updated_at,
                json_set(payload_json,'$.message_id','late-queue')
         FROM queue_entries WHERE message_id='source-00';",
    )?;
    migrate_to(&mut connection, current_migration().version)?;
    assert_eq!(queue_version(&connection, "source-00")?, (Some(1), Some(1)));
    assert_eq!(queue_version(&connection, "source-01")?, (None, None));
    assert_eq!(queue_version(&connection, "late-queue")?, (None, None));
    let (old_q, old_r, event_owners): (i64, i64, i64) = connection.query_row(
        "SELECT (SELECT COUNT(*) FROM current_read_qualification),
                (SELECT COUNT(*) FROM current_read_revisions),
                (SELECT COUNT(identity_incarnation) FROM audit_events)",
        [],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    assert_eq!((old_q, old_r, event_owners), (0, 0, 0));
    // Applying a recorded migration again cannot qualify a repaired body.
    connection.execute(
        "UPDATE queue_entries SET priority='normal' WHERE message_id='source-01'",
        [],
    )?;
    apply_migration(&mut connection, current_migration())?;
    assert_eq!(queue_version(&connection, "source-01")?, (None, None));
    Ok(())
}

#[test]
fn current_upgrade_transfers_old_acknowledgements_but_not_drift_or_negative_evidence() -> Result<()>
{
    let (mut connection, _) = legacy(5)?;
    migrate_to(&mut connection, 128)?;
    connection.execute_batch(
        "INSERT INTO current_read_revisions VALUES ('current-upgrade',1,27),('current-upgrade',2,27);",
    )?;
    for (id, incarnation, revision, state) in [
        ("source-00", 1, 23, "qualified"),
        ("source-01", 1, 24, "qualified"),
        ("source-02", 1, 25, "absent"),
        ("source-03", 1, 26, "qualified"),
        ("source-04", 2, 27, "unprepared"),
        ("source-00", 2, 27, "unprepared"),
        ("never-born", 1, 27, "unborn"),
    ] {
        let digest = if state == "qualified" {
            let payload: String = connection.query_row(
                "SELECT payload_json FROM queue_entries WHERE message_id=?1",
                [id],
                |row| row.get(0),
            )?;
            Some(bytes_digest(payload.as_bytes()))
        } else {
            None
        };
        connection.execute(
            "INSERT INTO current_read_qualification VALUES (?1,?2,'queue',?3,?4,?5,?6)",
            params![AGENT, incarnation, id, revision, state, digest],
        )?;
    }
    let (event_id, event_json): (String, String) = connection.query_row(
        "SELECT audit_event_id,data_json FROM audit_events WHERE kind='old-event'",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    connection.execute(
        "INSERT INTO current_read_qualification VALUES (?1,2,'event',?2,17,'qualified',?3)",
        params![AGENT, event_id, bytes_digest(event_json.as_bytes())],
    )?;
    connection.execute_batch(
        "UPDATE queue_entries SET payload_json=json_set(payload_json,'$.priority','background')
           WHERE message_id='source-01';
         DELETE FROM queue_entries WHERE message_id='source-03';",
    )?;
    apply_migration(&mut connection, current_migration())?;
    assert_eq!(
        queue_version(&connection, "source-00")?,
        (Some(1), Some(23))
    );
    for id in ["source-01", "source-02", "source-04"] {
        assert_eq!(queue_version(&connection, id)?, (None, None), "{id}");
    }
    let event_version: (i64, i64) = connection.query_row(
        "SELECT identity_incarnation,current_read_revision FROM audit_events WHERE audit_event_id=?1",
        [&event_id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    assert_eq!(event_version, (2, 17));
    let tombstones = connection
        .prepare(
            "SELECT record_id,identity_incarnation,prune_revision
                  FROM current_read_prune_tombstones ORDER BY record_id",
        )?
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, i64>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    assert_eq!(
        tombstones,
        vec![
            ("source-00".into(), 2, 27),
            ("source-02".into(), 1, 25),
            ("source-03".into(), 1, 26),
            ("source-04".into(), 2, 27)
        ]
    );
    let old_count: i64 = connection.query_row(
        "SELECT COUNT(*) FROM current_read_qualification",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(old_count, 8);
    Ok(())
}

#[test]
fn current_upgrade_binds_exact_episode_receipts_only_to_cold_history() -> Result<()> {
    use holon_domain::episode_memory::{
        EpisodeMemoryAuditBinding, EpisodeMemoryOutcome, EpisodeMemoryReceipt,
    };
    use holon_domain::{EpisodeMemoryInvocation, EpisodeMemoryKey};
    use holon_storage::episode_continuity::{
        insert_episode_memory_result_tx, EPISODE_MEMORY_PHASE,
    };

    let (mut connection, _) = legacy(0)?;
    migrate_to(&mut connection, 128)?;
    let tx = connection.transaction()?;
    let mut events = std::collections::BTreeMap::new();
    for kind in [
        "exact",
        "wrong-epoch",
        "wrong-seq",
        "fenced",
        "ambiguous",
        "unbound",
    ] {
        let (event, inserted) = append_audit_event_tx(
            &tx,
            Some(AGENT),
            &AuditEvent::legacy(kind, serde_json::json!({})),
        )?;
        assert!(inserted);
        events.insert(kind, event);
    }
    let binding = |kind: &str| {
        let event = &events[kind];
        EpisodeMemoryAuditBinding {
            audit_event_id: event.id.clone(),
            event_seq: event.event_seq,
            event_log_epoch: event.event_log_epoch.clone(),
        }
    };
    let mut wrong_epoch = binding("wrong-epoch");
    wrong_epoch.event_log_epoch = "another-log".into();
    let mut wrong_seq = binding("wrong-seq");
    wrong_seq.event_seq += 1;
    for (incarnation, audit_bindings) in [
        (1, vec![binding("ambiguous")]),
        (
            2,
            vec![
                binding("exact"),
                binding("fenced"),
                binding("ambiguous"),
                wrong_epoch,
                wrong_seq,
            ],
        ),
    ] {
        insert_episode_memory_result_tx(
            &tx,
            &EpisodeMemoryReceipt {
                phase: EPISODE_MEMORY_PHASE.into(),
                key: EpisodeMemoryKey {
                    agent_id: AGENT.into(),
                    identity_incarnation: incarnation,
                    actual_dispatch_turn_id: format!("turn-{incarnation}"),
                },
                invocation: EpisodeMemoryInvocation {
                    message_id: "message".into(),
                    turn_index: 1,
                },
                command_digest: "digest".into(),
                outcome: EpisodeMemoryOutcome {
                    episode_memory_changed: false,
                    business_fields_changed: false,
                    boundary_reason: None,
                    finalized_episode_id: None,
                    previous_builder_id: None,
                    active_builder_id: None,
                    compression_epoch_before: 0,
                    compression_epoch_after: 0,
                    archived_episode_count_before: 0,
                    archived_episode_count_after: 0,
                },
                agent_control_revision: 1,
                audit_bindings,
                index_bindings: vec![],
                committed_at: events["exact"].created_at,
            },
        )?;
    }
    tx.execute(
        "INSERT INTO current_read_revisions VALUES (?1,2,7)",
        [AGENT],
    )?;
    tx.execute(
        "INSERT INTO current_read_qualification VALUES (?1,2,'event',?2,7,'unprepared',NULL)",
        params![AGENT, events["fenced"].id],
    )?;
    tx.commit()?;
    apply_migration(&mut connection, current_migration())?;
    let fence_revision: i64 = connection.query_row(
        "SELECT prune_revision FROM current_read_prune_tombstones
         WHERE agent_id=?1 AND identity_incarnation=2 AND family='event' AND record_id=?2",
        params![AGENT, events["fenced"].id],
        |row| row.get(0),
    )?;
    assert_eq!(fence_revision, 7);
    for (kind, event) in events {
        let version: (Option<i64>, Option<i64>) = connection.query_row(
            "SELECT identity_incarnation,current_read_revision FROM audit_events WHERE audit_event_id=?1",
            [&event.id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        assert_eq!(version, ((kind == "exact").then_some(2), None), "{kind}");
    }
    Ok(())
}

#[test]
fn current_upgrade_requires_original_mandatory_input_membership() -> Result<()> {
    for sql in [
        "UPDATE input_evidence_eligibility SET mandatory=0 WHERE family='message' AND record_id='source-01'",
        "DELETE FROM input_evidence_eligibility WHERE family='message' AND record_id='source-01'",
        "DELETE FROM messages WHERE evidence_id='source-01'",
    ] {
        let (mut connection, _) = legacy(2)?;
        migrate_to(&mut connection, 128)?;
        connection.execute(sql, [])?;
        apply_migration(&mut connection, current_migration())?;
        assert_eq!(queue_version(&connection, "source-00")?, (Some(1), Some(1)));
        assert_eq!(queue_version(&connection, "source-01")?, (None, None), "{sql}");
    }
    Ok(())
}

#[test]
fn current_upgrade_never_borrows_another_or_unbound_seed_scope() -> Result<()> {
    for sql in [
        "UPDATE episode_continuity_seeds SET identity_incarnation=2",
        "UPDATE episode_continuity_seeds SET identity_incarnation=NULL",
        "UPDATE episode_continuity_seeds SET agent_id='foreign'",
        "UPDATE episode_continuity_seeds SET boundary_id='foreign'",
        "UPDATE episode_continuity_seeds SET source_kind='upgrade_unbound'",
        "UPDATE agent_episode_continuity SET mode='fresh_empty',seed_id=NULL",
        "UPDATE agent_identities SET payload_json=json_set(payload_json,'$.incarnation',2)",
        "UPDATE agent_identities SET payload_json=json_set(payload_json,'$.agent_id','foreign')",
        "UPDATE agent_identities SET payload_json=json_set(payload_json,'$.status','deleted')",
    ] {
        let (mut connection, _) = legacy(1)?;
        migrate_to(&mut connection, 128)?;
        connection.execute(sql, [])?;
        apply_migration(&mut connection, current_migration())?;
        assert_eq!(
            queue_version(&connection, "source-00")?,
            (None, None),
            "{sql}"
        );
    }
    Ok(())
}

#[test]
fn current_upgrade_propagates_sqlite_failure_and_rolls_back() -> Result<()> {
    let (mut connection, _) = legacy(1)?;
    migrate_to(&mut connection, 128)?;
    connection.execute_batch(
        "CREATE TRIGGER broken_upgrade BEFORE UPDATE ON queue_entries
         BEGIN SELECT RAISE(ABORT,'injected SQLite failure'); END;",
    )?;
    let error = apply_migration(&mut connection, current_migration()).unwrap_err();
    assert!(error.downcast_ref::<rusqlite::Error>().is_some());
    assert_eq!(
        connection.query_row("SELECT MAX(version) FROM schema_migrations", [], |row| row
            .get::<_, i64>(
            0
        ))?,
        128
    );
    connection.execute_batch("DROP TRIGGER broken_upgrade;")?;
    apply_migration(&mut connection, current_migration())?;
    assert_eq!(queue_version(&connection, "source-00")?, (Some(1), Some(1)));
    Ok(())
}
