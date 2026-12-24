use super::*;
use anyhow::Context;
use std::{
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};

use crate::{
    config::AppConfig,
    domain::execution_protocol::ExecutionAttemptState,
    host::RuntimeHost,
    provider::{AgentProvider, ProviderTurnRequest, ProviderTurnResponse, StubProvider},
    runtime::tests::support::claim_before_start,
    runtime_db::{
        evidence::{append_message_tx, upsert_agent_identity_tx, upsert_agent_state_tx},
        migrations::{apply_migration, current_schema_version, ensure_migration_table, MIGRATIONS},
        repositories::upsert_queue_entry_tx,
    },
    startup::StartupObservation,
    types::{
        AgentKind, AgentOwnership, AgentProfilePreset, AgentState, AgentVisibility, AuthorityClass,
        MessageBody, MessageEnvelope, MessageKind, MessageOrigin, Priority, QueueEntryRecord,
        QueueEntryStatus,
    },
};

pub(super) fn migrate_through(db: &mut rusqlite::Connection, version: i64) -> Result<()> {
    let current = current_schema_version(db)?;
    for migration in MIGRATIONS
        .iter()
        .filter(|m| m.version > current && m.version <= version)
    {
        apply_migration(db, migration)?;
    }
    assert_eq!(current_schema_version(db)?, version);
    Ok(())
}

fn start_v129_fixture(db: &mut rusqlite::Connection) -> Result<()> {
    db.execute_batch("PRAGMA foreign_keys=ON")?;
    ensure_migration_table(db)?;
    migrate_through(db, 129)
}

#[test]
fn repairs_skipped_v130_candidate_without_claiming_retained_body() -> Result<()> {
    let mut db = rusqlite::Connection::open_in_memory()?;
    start_v129_fixture(&mut db)?;
    let tx = db.transaction()?;
    let identity = AgentIdentityRecord::new(
        "repair-agent",
        AgentKind::Named,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    upsert_agent_identity_tx(&tx, &identity)?;
    tx.execute(
        "INSERT OR IGNORE INTO agent_episode_continuity
             (agent_id,identity_incarnation,policy_version,mode,seed_id,bound_at)
             VALUES ('repair-agent',?1,1,'fresh_empty',NULL,'2026-01-01T00:00:00Z')",
        [identity.incarnation],
    )?;
    tx.execute(
        "INSERT INTO messages(evidence_id,agent_id,created_at,kind,payload_json)
             VALUES ('skipped','repair-agent','2026-01-01T00:00:00Z','operator','{}')",
        [],
    )?;
    for incarnation in [identity.incarnation, identity.incarnation + 1] {
        tx.execute(
            "INSERT INTO input_evidence_current
                 (agent_id,identity_incarnation,family,record_id,revision,fingerprint_json,
                  availability,qualification)
                 VALUES ('repair-agent',?1,'message','skipped',7,'{}','present','legacy_prepared')",
            [incarnation],
        )?;
    }
    let (proven, inserted) = append_message_tx(
        &tx,
        &MessageEnvelope::new(
            &identity.agent_id,
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: None,
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: "historical committed writer".into(),
            },
        ),
    )?;
    assert!(inserted);
    let payload: String = tx.query_row(
        "SELECT payload_json FROM messages WHERE agent_id=?1 AND evidence_id=?2",
        params![identity.agent_id, proven.id],
        |row| row.get(0),
    )?;
    tx.execute(
        "INSERT INTO input_evidence_current
               (agent_id,identity_incarnation,family,record_id,revision,content_digest,
                fingerprint_json,availability,qualification)
             VALUES ('repair-agent',?1,'message',?2,8,?3,'{}','present','committed_writer')",
        params![
            identity.incarnation,
            proven.id,
            bytes_digest(payload.as_bytes())
        ],
    )?;
    tx.commit()?;
    for migration in MIGRATIONS
        .iter()
        .filter(|m| (130..=132).contains(&m.version))
    {
        apply_migration(&mut db, migration)?;
        let count: i64 = db.query_row(
            "SELECT COUNT(*) FROM input_evidence_prune_tombstones WHERE record_id='skipped'",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(count, i64::from(migration.version == 132));
        let owner: Option<u64> = db.query_row(
            "SELECT identity_incarnation FROM messages WHERE evidence_id=?1",
            [&proven.id],
            |row| row.get(0),
        )?;
        assert_eq!(
            owner,
            (migration.version == 132).then_some(identity.incarnation)
        );
    }
    assert_eq!(current_schema_version(&db)?, 132);
    let tx = db.transaction()?;
    repair_tx(&tx, &mut EvidencePass::default())?;
    let evidence: (u64, i64, String, String, Option<i64>) = tx.query_row(
            "SELECT p.identity_incarnation,p.prune_revision,a.disposition,a.reason,
                    m.identity_incarnation
             FROM input_evidence_prune_tombstones p
             JOIN input_evidence_ownership_audit a USING (agent_id,identity_incarnation,family,record_id)
             JOIN messages m ON m.agent_id=p.agent_id AND m.evidence_id=p.record_id
             WHERE p.record_id='skipped'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )?;
    assert_eq!(
        evidence,
        (
            identity.incarnation,
            7,
            "degraded".into(),
            "v132_unproven_historical_ownership".into(),
            None
        )
    );
    let recovered: (i64, String, String, i64) = tx.query_row(
        "SELECT m.input_evidence_revision,a.disposition,a.reason,
                    (SELECT COUNT(*) FROM input_evidence_prune_tombstones p
                       WHERE p.agent_id=m.agent_id AND p.record_id=m.evidence_id)
             FROM messages m JOIN input_evidence_ownership_audit a
               ON a.agent_id=m.agent_id AND a.identity_incarnation=m.identity_incarnation
               AND a.family='message' AND a.record_id=m.evidence_id
             WHERE m.evidence_id=?1",
        [&proven.id],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
    )?;
    assert_eq!(
        recovered,
        (
            8,
            "recovered".into(),
            "v132_restored_proven_historical_ownership".into(),
            0
        )
    );
    tx.commit()?;
    Ok(())
}

#[test]
fn restores_only_verified_birth_for_legacy_queue_message() -> Result<()> {
    for (birth, another_incarnation, expected) in [
        (Some(7), false, Some(7)),
        (Some(0), false, None),
        (Some(9), false, None),
        (Some(7), true, None),
        (None, false, None),
    ] {
        let home = tempfile::tempdir()?;
        let config = hermetic_app_config(&home)?;
        let message = seed_legacy_startup_queue(&config, 130)?;
        let mut db = rusqlite::Connection::open(config.runtime_db_path())?;
        let incarnation: i64 = db.query_row(
            "SELECT identity_incarnation FROM queue_entries WHERE message_id=?1",
            [&message.id],
            |row| row.get(0),
        )?;
        db.execute(
            "INSERT INTO input_query_birth_cursors VALUES (?1,?2,8), (?1,?3,8)",
            params![message.agent_id, incarnation, incarnation + 1],
        )?;
        if let Some(birth) = birth {
            db.execute(
                "INSERT INTO input_query_birth_members VALUES (?1,?2,'message',?3,?4)",
                params![
                    message.agent_id,
                    incarnation + i64::from(another_incarnation),
                    message.id,
                    birth
                ],
            )?;
        }
        migrate_through(&mut db, 132)?;
        let (owner, seq): (i64, Option<i64>) = db.query_row(
            "SELECT identity_incarnation,input_evidence_birth_seq
                 FROM messages WHERE agent_id=?1 AND evidence_id=?2",
            params![message.agent_id, message.id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        assert_eq!(owner, incarnation);
        assert_eq!(
            seq, expected,
            "birth={birth:?}, other={another_incarnation}"
        );
        let cursor: i64 = db.query_row(
            "SELECT high_water FROM input_query_birth_cursors
                 WHERE agent_id=?1 AND identity_incarnation=?2",
            params![message.agent_id, incarnation],
            |row| row.get(0),
        )?;
        assert_eq!(cursor, 8);
    }
    Ok(())
}

#[test]
fn verifies_inherited_first_import_seal_before_restoring_history() -> Result<()> {
    use holon_storage::episode_continuity::UPGRADE_BOUNDARY_KEY;

    for tamper in [None, Some("source"), Some("work"), Some("body")] {
        let mut db = rusqlite::Connection::open_in_memory()?;
        start_v129_fixture(&mut db)?;
        migrate_through(&mut db, 130)?;
        let tx = db.transaction()?;
        let identity = AgentIdentityRecord::new(
            "first-import-agent",
            AgentKind::Named,
            AgentVisibility::Public,
            AgentOwnership::SelfOwned,
            AgentProfilePreset::PublicNamed,
            None,
            None,
        );
        upsert_agent_identity_tx(&tx, &identity)?;
        let (message, inserted) = append_message_tx(
            &tx,
            &MessageEnvelope::new(
                &identity.agent_id,
                MessageKind::OperatorPrompt,
                MessageOrigin::Operator {
                    actor_id: None,
                    actor_display_name: None,
                },
                AuthorityClass::OperatorInstruction,
                Priority::Normal,
                MessageBody::Text {
                    text: "legacy body".into(),
                },
            ),
        )?;
        assert!(inserted);
        let payload: String = tx.query_row(
            "SELECT payload_json FROM messages WHERE evidence_id=?1",
            [&message.id],
            |row| row.get(0),
        )?;
        let digest = bytes_digest(payload.as_bytes());
        let fingerprint = serde_json::json!({"frozen_payload_digest": digest}).to_string();
        let source_hash = bytes_digest(b"frozen source observation");
        let sources = bytes_digest(&serde_json::to_vec(&[(&message.id, &source_hash)])?);
        let work = bytes_digest(&serde_json::to_vec(&[("work-root", "present")])?);
        let members = [(
            Key::new(Family::Message, &message.id),
            &fingerprint,
            None::<String>,
        )];
        let seal = bytes_digest(&serde_json::to_vec(&(members, sources, work))?);

        assert_eq!(
            tx.execute(
                "INSERT INTO episode_continuity_seeds
                   (seed_id,agent_id,policy_version,boundary_id,identity_incarnation,source_kind,
                    roots_json,candidate_payloads_json,import_required,captured_at)
                 SELECT 'test-seed',?1,1,value,NULL,'upgrade_unbound','{}','{}',1,'2026-01-01'
                 FROM runtime_metadata WHERE key=?2",
                params![identity.agent_id, UPGRADE_BOUNDARY_KEY],
            )?,
            1
        );
        assert_eq!(
            tx.execute(
                "UPDATE agent_episode_continuity
                     SET mode='legacy_adopted',seed_id='test-seed'
                     WHERE agent_id=?1 AND identity_incarnation=?2 AND policy_version=1",
                params![identity.agent_id, identity.incarnation],
            )?,
            1
        );
        tx.execute(
            "INSERT INTO episode_continuity_imports
                 VALUES ('test-seed',?1,'{\"work_item_ids\":[\"work-root\"]}','2026-01-01')",
            [bytes_digest(b"checkpoint")],
        )?;
        tx.execute(
            "INSERT INTO input_evidence_captures VALUES ('test-seed','first_import',1,0,?1)",
            [seal],
        )?;
        tx.execute(
            "INSERT INTO input_evidence_eligibility
                 VALUES ('test-seed','first_import','message',?1,?2,1)",
            params![message.id, fingerprint],
        )?;
        tx.execute(
            "INSERT INTO input_evidence_execution_seed_sources
                 VALUES ('test-seed','upgrade',?1,'{}',?2),
                        ('test-seed','upgrade','unselected-message','{}','unselected')",
            params![
                message.id,
                if tamper == Some("source") {
                    "changed"
                } else {
                    &source_hash
                }
            ],
        )?;
        tx.execute(
            "INSERT INTO input_evidence_execution_seed_work
                 VALUES ('test-seed','work-root','upgrade',?1),
                        ('test-seed','unselected-work','upgrade','absent')",
            [if tamper == Some("work") {
                "absent"
            } else {
                "present"
            }],
        )?;
        tx.execute(
            "INSERT INTO input_evidence_current
                 (agent_id,identity_incarnation,family,record_id,revision,content_digest,
                  fingerprint_json,availability,qualification,seed_id)
                 VALUES (?1,?2,'message',?3,7,?4,?5,'present','legacy_prepared','test-seed')",
            params![
                identity.agent_id,
                identity.incarnation,
                message.id,
                digest,
                fingerprint
            ],
        )?;
        if tamper == Some("body") {
            tx.execute(
                "UPDATE messages SET payload_json='{}' WHERE evidence_id=?1",
                [&message.id],
            )?;
        }
        tx.commit()?;

        migrate_through(&mut db, 132)?;
        let (owner, tombstones): (Option<u64>, i64) = db.query_row(
            "SELECT identity_incarnation,
                    (SELECT COUNT(*) FROM input_evidence_prune_tombstones p
                       WHERE p.agent_id=messages.agent_id AND p.identity_incarnation=?3
                         AND p.family='message' AND p.record_id=messages.evidence_id)
                 FROM messages WHERE agent_id=?1 AND evidence_id=?2",
            params![identity.agent_id, message.id, identity.incarnation],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        assert_eq!(
            (owner, tombstones),
            (
                tamper.is_none().then_some(identity.incarnation),
                i64::from(tamper.is_some())
            ),
            "tamper={tamper:?}",
        );
    }
    Ok(())
}

#[test]
fn quarantines_consumed_missing_and_corrupt_legacy_queue_inputs() -> Result<()> {
    for defect in ["consumed", "missing", "corrupt"] {
        let home = tempfile::tempdir()?;
        let config = hermetic_app_config(&home)?;
        let message = seed_legacy_startup_queue(&config, 130)?;
        let mut db = rusqlite::Connection::open(config.runtime_db_path())?;
        match defect {
            "consumed" => {
                let tx = db.transaction()?;
                let mut turn = crate::types::TurnRecord::new(&message.agent_id, "old-turn", 1);
                turn.input_message_ids.push(message.id.clone());
                crate::runtime_db::repositories::upsert_turn_record_tx(&tx, &turn)?;
                tx.commit()?;
            }
            "missing" => {
                db.execute("DELETE FROM messages WHERE evidence_id=?1", [&message.id])?;
            }
            "corrupt" => {
                db.execute(
                    "UPDATE messages SET payload_json='{}' WHERE evidence_id=?1",
                    [&message.id],
                )?;
            }
            _ => unreachable!(),
        }
        migrate_through(&mut db, 132)?;
        let tx = db.transaction()?;
        repair_tx(&tx, &mut EvidencePass::default())?;
        let (status, payload, prune, disposition, reason): (String, String, i64, String, String) =
            tx.query_row(
                "SELECT q.status,q.payload_json,p.prune_revision,a.disposition,a.reason
                     FROM queue_entries q JOIN input_evidence_prune_tombstones p
                       ON p.agent_id=q.agent_id AND p.identity_incarnation=q.identity_incarnation
                       AND p.family='message' AND p.record_id=q.message_id
                     JOIN input_evidence_ownership_audit a
                       ON a.agent_id=p.agent_id AND a.identity_incarnation=p.identity_incarnation
                       AND a.family=p.family AND a.record_id=p.record_id
                     WHERE q.message_id=?1",
                [&message.id],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                    ))
                },
            )
            .with_context(|| format!("locate quarantine and audit for {defect} body"))?;
        assert_eq!(status, "quarantined", "{defect}");
        assert_eq!(
            serde_json::from_str::<QueueEntryRecord>(&payload)?.status,
            QueueEntryStatus::Quarantined
        );
        assert_eq!(prune, 7);
        assert_eq!(disposition, "degraded");
        let suffix = if defect == "consumed" {
            "consumed"
        } else {
            "invalid"
        };
        assert_eq!(reason, format!("v132_quarantined_{suffix}_queue_message"));
        tx.commit()?;
    }
    Ok(())
}

#[test]
fn queue_repair_visits_all_pages_while_changing_status() -> Result<()> {
    let home = tempfile::tempdir()?;
    let config = hermetic_app_config(&home)?;
    let message = seed_legacy_startup_queue(&config, 130)?;
    let mut db = rusqlite::Connection::open(config.runtime_db_path())?;
    let tx = db.transaction()?;
    for i in 0..151 {
        let entry = QueueEntryRecord {
            agent_id: message.agent_id.clone(),
            message_id: format!("missing-{i}"),
            priority: message.priority.clone(),
            status: QueueEntryStatus::Queued,
            created_at: message.created_at,
            updated_at: message.created_at,
        };
        assert!(upsert_queue_entry_tx(&tx, &entry)?);
    }
    tx.execute(
        "UPDATE queue_entries SET identity_incarnation=1,current_read_revision=1
                     WHERE identity_incarnation IS NULL",
        [],
    )?;
    tx.commit()?;
    migrate_through(&mut db, 132)?;
    let quarantined: i64 = db.query_row(
            "SELECT count(*) FROM queue_entries WHERE status='quarantined' AND message_id LIKE 'missing-%'",
            [], |r| r.get(0))?;
    assert_eq!(quarantined, 151);
    let revision: i64 = db.query_row(
        "SELECT input_evidence_revision FROM messages WHERE evidence_id=?1",
        [&message.id],
        |r| r.get(0),
    )?;
    assert_eq!(revision, 7);
    Ok(())
}

struct CountingProvider(Arc<AtomicUsize>);

#[async_trait::async_trait]
impl AgentProvider for CountingProvider {
    async fn complete_turn(&self, request: ProviderTurnRequest) -> Result<ProviderTurnResponse> {
        self.0.fetch_add(1, Ordering::SeqCst);
        StubProvider::new("fixture reply")
            .complete_turn(request)
            .await
    }
}

/// CI hosts have no ambient provider credentials, so an empty config home
/// fails model resolution. Pin an explicit default model like the cold
/// start tests to keep the load hermetic.
fn hermetic_app_config(home: &tempfile::TempDir) -> Result<AppConfig> {
    std::fs::write(
        home.path().join("config.json"),
        r#"{"model":{"default":"openai/gpt-5.4"}}"#,
    )?;
    Ok(AppConfig::load_with_home(Some(home.path().to_path_buf()))?)
}

/// Seed through the actual v129 writers and migration chain. The frozen
/// metadata disagrees with the canonical metadata, but the bytes are
/// identical: v130 must leave a scoped tombstone, not bind the body.
fn seed_legacy_startup_queue(config: &AppConfig, version: i64) -> Result<MessageEnvelope> {
    use holon_storage::episode_continuity::bytes_digest;

    let path = config.runtime_db_path();
    std::fs::create_dir_all(path.parent().expect("runtime db directory"))?;
    let mut db = rusqlite::Connection::open(path)?;
    start_v129_fixture(&mut db)?;
    let tx = db.transaction()?;
    let identity = AgentIdentityRecord::new(
        "older-queue-owner",
        AgentKind::Named,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    upsert_agent_identity_tx(&tx, &identity)?;
    upsert_agent_state_tx(&tx, &AgentState::new(&identity.agent_id))?;
    tx.execute(
        "INSERT OR IGNORE INTO agent_episode_continuity
             (agent_id,identity_incarnation,policy_version,mode,seed_id,bound_at)
             VALUES (?1,?2,1,'fresh_empty',NULL,'2026-01-01T00:00:00Z')",
        params![identity.agent_id, identity.incarnation],
    )?;
    let mut message = MessageEnvelope::new(
        &identity.agent_id,
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "pending across upgrade".into(),
        },
    );
    message.turn_id = Some(crate::ids::turn_id());
    let (message, inserted) = append_message_tx(&tx, &message)?;
    assert!(inserted);
    assert!(upsert_queue_entry_tx(
        &tx,
        &QueueEntryRecord {
            agent_id: message.agent_id.clone(),
            message_id: message.id.clone(),
            priority: message.priority.clone(),
            status: QueueEntryStatus::Queued,
            created_at: message.created_at,
            updated_at: message.created_at,
        }
    )?);
    // The repository upsert only writes the business row. At the v129
    // cutoff a committed queue write already has its CurrentRead stamp.
    // Model that pre-existing ownership without touching Message ownership.
    assert_eq!(
        tx.execute(
            "UPDATE queue_entries SET identity_incarnation=?2,current_read_revision=1
                 WHERE message_id=?1 AND identity_incarnation IS NULL",
            params![message.id, identity.incarnation],
        )?,
        1,
    );
    let (payload, hash): (String, Option<String>) = tx.query_row(
        "SELECT payload_json,content_hash FROM messages WHERE agent_id=?1 AND evidence_id=?2",
        params![message.agent_id, message.id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let fingerprint = serde_json::json!({
        "content_hash": hash,
        "sequence": message.message_seq,
        "created_at": "2025-01-01T00:00:00Z",
        "revision_marker": "canonical_body",
        "payload_bytes": payload.len(),
    });
    tx.execute(
        "INSERT INTO input_evidence_current
             (agent_id,identity_incarnation,family,record_id,revision,content_digest,
              fingerprint_json,availability,qualification)
             VALUES (?1,?2,'message',?3,7,?4,?5,'present','committed_writer')",
        params![
            identity.agent_id,
            identity.incarnation,
            message.id,
            bytes_digest(payload.as_bytes()),
            fingerprint.to_string(),
        ],
    )?;
    tx.commit()?;
    migrate_through(&mut db, version)?;
    if version == 130 {
        let revision: i64 = db.query_row(
                "SELECT prune_revision FROM input_evidence_prune_tombstones
                 WHERE agent_id=?1 AND identity_incarnation=?2 AND family='message' AND record_id=?3",
                params![identity.agent_id, identity.incarnation, message.id],
                |r| r.get(0),
            )?;
        assert_eq!(revision, 7);
    }
    Ok(message)
}

#[tokio::test]
async fn cold_start_delivers_pruned_pending_input_once_from_129() -> Result<()> {
    assert_cold_start_delivers_pruned_pending_input_once(129, false).await
}

#[tokio::test]
async fn cold_start_delivers_pruned_pending_input_once_from_130() -> Result<()> {
    assert_cold_start_delivers_pruned_pending_input_once(130, false).await
}

#[tokio::test]
async fn cold_start_recovers_claim_only_input_once_from_129() -> Result<()> {
    assert_cold_start_delivers_pruned_pending_input_once(129, true).await
}

#[tokio::test]
async fn cold_start_recovers_claim_only_input_once_from_130() -> Result<()> {
    assert_cold_start_delivers_pruned_pending_input_once(130, true).await
}

async fn assert_cold_start_delivers_pruned_pending_input_once(
    version: i64,
    claim_before_restart: bool,
) -> Result<()> {
    let home = tempfile::tempdir()?;
    std::fs::write(
        home.path().join("config.json"),
        r#"{"model":{"default":"openai/gpt-5.4"}}"#,
    )?;
    let mut config = AppConfig::load_with_home(Some(home.path().to_path_buf()))?;
    config.user_home_dir = Some(home.path().to_path_buf());
    let message = seed_legacy_startup_queue(&config, version)?;
    let calls = Arc::new(AtomicUsize::new(0));
    let open = || {
        RuntimeHost::new_with_provider(config.clone(), Arc::new(CountingProvider(calls.clone())))
    };
    let host = open()?;
    let read_queue = |host: &RuntimeHost| {
        host.runtime_db().with_read(|db| {
                    Ok(db.query_row(
                        "SELECT q.status,m.input_evidence_revision
                         FROM queue_entries q JOIN messages m
                           ON m.agent_id=q.agent_id AND m.evidence_id=q.message_id
                           AND m.identity_incarnation=q.identity_incarnation
                         WHERE q.agent_id=?1 AND q.message_id=?2
                           AND NOT EXISTS (SELECT 1 FROM input_evidence_prune_tombstones p
                             WHERE p.agent_id=q.agent_id AND p.identity_incarnation=q.identity_incarnation
                               AND p.family='message' AND p.record_id=q.message_id)",
                        params![message.agent_id, message.id],
                        |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)),
                    )?)
                })
    };
    let source_turn = message
        .turn_id
        .as_deref()
        .context("missing source turn ID")?;
    let read_execution = |host: &RuntimeHost| {
        host.runtime_db()
            .transitions()
            .load_execution_protocol_state_if_initialized(&message.agent_id)?
            .context("missing execution protocol state")
    };
    let predecessor = if claim_before_restart {
        let observation = StartupObservation::new();
        let (_, dispatch) = host
            .recover_startup_deferred_observed(&observation)
            .await
            .context("recover startup before the Claim-only cutoff")?;
        assert_eq!(read_queue(&host)?, ("queued".into(), 7));
        let runtime = host
            .try_get_loaded_runtime(&message.agent_id)
            .await
            .context("startup did not activate queue owner")?;
        claim_before_start(&runtime, &message.id).await?;
        assert_eq!(read_queue(&host)?, ("dequeued".into(), 7));
        assert!(runtime.storage().read_turn_by_id(source_turn)?.is_none());
        let execution = read_execution(&host)?;
        let (attempt_id, attempt) = execution
            .attempts
            .iter()
            .find(|(_, attempt)| attempt.source_message_id.as_deref() == Some(message.id.as_str()))
            .context("Claim did not persist an Attempt")?;
        assert_eq!(attempt.state, ExecutionAttemptState::Open);
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        drop(runtime);
        drop(dispatch); // Abort the gate; never let this instance start the Turn.
        host.shutdown().await?;
        assert_eq!(read_queue(&host)?, ("dequeued".into(), 7));
        assert_eq!(
            read_execution(&host)?.attempts[attempt_id].state,
            ExecutionAttemptState::Open
        );
        Some(attempt_id.clone())
    } else {
        None
    };
    let host = if claim_before_restart {
        drop(host);
        open()?
    } else {
        host
    };
    let observation = StartupObservation::new();
    let (_, dispatch) = host
        .recover_startup_deferred_observed(&observation)
        .await
        .context("recover startup before releasing dispatch")?;
    host.prepare_default_runtime_for_serve_observed(&observation)
        .await?;
    let expected = if claim_before_restart {
        "interrupted"
    } else {
        "queued"
    };
    assert_eq!(read_queue(&host)?, (expected.into(), 7));
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    dispatch.release();
    tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                match read_queue(&host)?.0.as_str() {
                    "processed" => return Ok::<(), anyhow::Error>(()),
                    "queued" | "dequeued" | "interrupted" => {
                        tokio::time::sleep(Duration::from_millis(20)).await
                    }
                    unexpected => anyhow::bail!("v{version} input settled as {unexpected}"),
                }
            }
        })
        .await
        .with_context(|| {
            format!(
                "v{version} input did not reach processed after dispatch (queue: {:?}, provider calls: {})",
                read_queue(&host).map(|row| row.0),
                calls.load(Ordering::SeqCst),
            )
        })??;
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    if let Some(predecessor) = predecessor {
        let execution = read_execution(&host)?;
        let old = &execution.attempts[&predecessor];
        assert_eq!(old.state, ExecutionAttemptState::Interrupted);
        let successor = execution
            .attempts
            .values()
            .find(|attempt| attempt.recovery_of_attempt_id.as_deref() == Some(predecessor.as_str()))
            .context("native recovery did not link its successor to the original Claim")?;
        assert_eq!(
            successor.source_message_id.as_deref(),
            Some(message.id.as_str())
        );
        let runtime = host
            .try_get_loaded_runtime(&message.agent_id)
            .await
            .context("recovered runtime disappeared")?;
        assert!(runtime.storage().read_turn_by_id(source_turn)?.is_none());
    }
    // Native execution refreshes the Message revision as it binds the
    // conversation input. Cold startup must preserve that settled revision.
    let settled = read_queue(&host)?;
    assert_eq!(settled.0, "processed");
    assert!(settled.1 >= 7);
    host.shutdown().await?;
    drop(host);

    let host = open()?;
    let observation = StartupObservation::new();
    let (_, dispatch) = host.recover_startup_deferred_observed(&observation).await?;
    host.prepare_default_runtime_for_serve_observed(&observation)
        .await?;
    assert_eq!(read_queue(&host)?, settled);
    assert!(!host
        .runtime_db()
        .queue_entries()
        .recovery_candidate_agent_ids()?
        .contains(&message.agent_id));
    dispatch.release();
    host.shutdown().await?;
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    Ok(())
}

pub(super) fn seed_v129_stale_seal_fixture(
    db: &mut rusqlite::Connection,
) -> Result<AgentIdentityRecord> {
    use crate::types::{BriefKind, BriefRecord};
    use holon_storage::episode_continuity::{bytes_digest, UPGRADE_BOUNDARY_KEY};

    start_v129_fixture(db)?;
    let tx = db.transaction()?;
    let identity = AgentIdentityRecord::new(
        "stale-seal-agent",
        AgentKind::Named,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    upsert_agent_identity_tx(&tx, &identity)?;
    tx.execute(
        "INSERT INTO episode_continuity_seeds
               (seed_id,agent_id,policy_version,boundary_id,identity_incarnation,source_kind,
                roots_json,candidate_payloads_json,import_required,captured_at)
             SELECT 'stale-seed',?1,1,value,?2,'upgrade_identity','{}','{}',0,'2026-01-01T00:00:00Z'
             FROM runtime_metadata WHERE key=?3",
        params![
            identity.agent_id,
            identity.incarnation,
            UPGRADE_BOUNDARY_KEY
        ],
    )?;
    tx.execute(
        "INSERT OR REPLACE INTO agent_episode_continuity
               (agent_id,identity_incarnation,policy_version,mode,seed_id,bound_at)
             VALUES (?1,?2,1,'legacy_adopted','stale-seed','2026-01-01T00:00:00Z')",
        params![identity.agent_id, identity.incarnation],
    )?;

    // Valid Message, Brief (where content_hash hashes brief text, not payload_json),
    // hashless ToolExecution, and tampered Message.
    let mut valid_msg = MessageEnvelope::new(
        &identity.agent_id,
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "hello from v123 repaired history".into(),
        },
    );
    valid_msg.id = "msg-valid".into();
    let (valid_msg, _) = append_message_tx(&tx, &valid_msg)?;
    let (valid_msg_seq, valid_msg_created, valid_msg_payload): (i64, String, String) = tx
        .query_row(
        "SELECT message_seq,created_at,payload_json FROM messages WHERE evidence_id='msg-valid'",
        [],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    let valid_msg_digest = bytes_digest(valid_msg_payload.as_bytes());
    let valid_msg_fp = serde_json::json!({
        "content_hash": format!("sha256:{valid_msg_digest}"),
        "sequence": valid_msg_seq,
        "turn_index": null,
        "created_at": valid_msg_created,
        "owner_kind": null,
        "owner_id": null,
        "revision_marker": "canonical_body",
        "payload_bytes": valid_msg_payload.len(),
        "related_turn_id": null,
        "frozen_payload_digest": valid_msg_digest,
    })
    .to_string();

    let mut brief = BriefRecord::new(
        &identity.agent_id,
        BriefKind::Result,
        "brief text whose hash differs from payload_json",
        None,
        None,
    );
    brief.id = "brief-valid".into();
    let brief_text_hash = format!("sha256:{}", bytes_digest(b"brief text"));
    let brief_payload = serde_json::to_string(&brief)?;
    let brief_digest = bytes_digest(brief_payload.as_bytes());
    let brief_created = brief.created_at.to_rfc3339();
    tx.execute(
            "INSERT INTO briefs(evidence_id,agent_id,created_at,kind,content_hash,payload_json,created_event_seq)
             VALUES ('brief-valid',?1,?2,'result',?3,?4,0)",
            params![identity.agent_id, brief_created, brief_text_hash, brief_payload],
        )?;
    let brief_fp = serde_json::json!({
        "content_hash": brief_text_hash,
        "sequence": null,
        "turn_index": null,
        "created_at": brief_created,
        "owner_kind": null,
        "owner_id": null,
        "revision_marker": "0",
        "payload_bytes": brief_payload.len(),
        "related_turn_id": null,
    })
    .to_string();

    let tool_created = "2026-01-01T00:00:00Z".to_string();
    let tool_payload = serde_json::json!({
        "id": "tool-hashless",
        "agent_id": identity.agent_id,
        "turn_id": "turn-1",
        "tool_name": "shell",
        "input": {"cmd": "true"},
        "output": {"ok": true},
        "created_at": tool_created,
    })
    .to_string();
    let tool_digest = bytes_digest(tool_payload.as_bytes());
    tx.execute(
            "INSERT INTO tool_executions(evidence_id,agent_id,turn_id,kind,created_at,content_hash,payload_json)
             VALUES ('tool-hashless',?1,'turn-1','shell',?2,NULL,?3)",
            params![identity.agent_id, tool_created, tool_payload],
        )?;
    let tool_fp = serde_json::json!({
        "content_hash": null,
        "sequence": null,
        "turn_index": null,
        "created_at": tool_created,
        "owner_kind": null,
        "owner_id": null,
        "revision_marker": "canonical_body",
        "payload_bytes": tool_payload.len(),
        "related_turn_id": null,
    })
    .to_string();

    let mut tampered_msg = valid_msg.clone();
    tampered_msg.id = "msg-tampered".into();
    let _ = append_message_tx(&tx, &tampered_msg)?;
    let (tampered_seq, tampered_created, tampered_orig_payload): (i64, String, String) = tx
        .query_row(
        "SELECT message_seq,created_at,payload_json FROM messages WHERE evidence_id='msg-tampered'",
        [],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    let tampered_orig_digest = bytes_digest(tampered_orig_payload.as_bytes());
    let tampered_fp = serde_json::json!({
        "content_hash": format!("sha256:{tampered_orig_digest}"),
        "sequence": tampered_seq,
        "turn_index": null,
        "created_at": tampered_created,
        "owner_kind": null,
        "owner_id": null,
        "revision_marker": "canonical_body",
        "payload_bytes": tampered_orig_payload.len(),
        "related_turn_id": null,
        "frozen_payload_digest": tampered_orig_digest,
    })
    .to_string();
    tx.execute(
        "UPDATE messages SET payload_json='{\"tampered\":true}' WHERE evidence_id='msg-tampered'",
        [],
    )?;

    // Stale capture seal simulating v115/v119/v123/v124 in-place eligibility repair.
    tx.execute(
        "INSERT INTO input_evidence_captures VALUES ('stale-seed','upgrade',1,1,?1)",
        ["0".repeat(64)],
    )?;
    for (family, id, fp, digest, rev) in [
        (
            "message",
            "msg-valid",
            &valid_msg_fp,
            &valid_msg_digest,
            5_i64,
        ),
        ("brief", "brief-valid", &brief_fp, &brief_digest, 6_i64),
        (
            "tool_execution",
            "tool-hashless",
            &tool_fp,
            &tool_digest,
            7_i64,
        ),
        (
            "message",
            "msg-tampered",
            &tampered_fp,
            &tampered_orig_digest,
            8_i64,
        ),
    ] {
        tx.execute(
            "INSERT INTO input_evidence_eligibility
                 VALUES ('stale-seed','upgrade',?1,?2,?3,1)",
            params![family, id, fp],
        )?;
        tx.execute(
            "INSERT INTO input_evidence_current
                 (agent_id,identity_incarnation,family,record_id,revision,content_digest,
                  fingerprint_json,availability,qualification,seed_id)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,'present','legacy_prepared','stale-seed')",
            params![
                identity.agent_id,
                identity.incarnation,
                family,
                id,
                rev,
                digest,
                fp
            ],
        )?;
    }
    tx.execute(
        "INSERT INTO input_query_birth_cursors(agent_id,identity_incarnation,high_water)
             VALUES (?1,?2,3)",
        params![identity.agent_id, identity.incarnation],
    )?;
    tx.execute(
            "INSERT INTO input_query_birth_members(agent_id,identity_incarnation,birth_seq,family,record_id)
             VALUES (?1,?2,2,'brief','brief-valid')",
            params![identity.agent_id, identity.incarnation],
        )?;
    tx.commit()?;

    Ok(identity)
}

pub(super) fn seed_v132_stale_seal_fixture(
    db: &mut rusqlite::Connection,
) -> Result<AgentIdentityRecord> {
    let identity = seed_v129_stale_seal_fixture(db)?;
    // Through v132, the stale outer capture seal causes all 4 records to be tombstoned.
    migrate_through(db, 132)?;
    let pre_v133_tombstones: i64 = db.query_row(
        "SELECT COUNT(*) FROM input_evidence_prune_tombstones WHERE agent_id=?1",
        [&identity.agent_id],
        |r| r.get(0),
    )?;
    assert_eq!(pre_v133_tombstones, 4);

    // Add a real user/retention prune tombstone that must NEVER be removed by v133.
    db.execute(
        "INSERT INTO input_evidence_prune_tombstones
               (agent_id,identity_incarnation,family,record_id,prune_revision)
             VALUES (?1,?2,'message','user-pruned-msg',99)",
        params![identity.agent_id, identity.incarnation],
    )?;

    Ok(identity)
}

#[test]
fn v133_reclaims_stale_seal_and_brief_records_before_dropping_shadow_tables() -> Result<()> {
    use holon_storage::migrations::{
        RETIRED_SHADOW_QUALIFICATION_TABLES, RETIRED_SHADOW_QUALIFICATION_VIEWS,
    };

    let mut db = rusqlite::Connection::open_in_memory()?;
    let identity = seed_v132_stale_seal_fixture(&mut db)?;

    // Migrate v133: reclaims valid records, preserves tampered & user-pruned tombstones,
    // and physically drops all retired shadow views/tables.
    migrate_through(&mut db, 133)?;

    let msg_owner: (Option<i64>, Option<i64>) = db.query_row(
        "SELECT identity_incarnation,input_evidence_revision
             FROM messages WHERE agent_id=?1 AND evidence_id='msg-valid'",
        [&identity.agent_id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    assert_eq!(msg_owner, (Some(1), Some(5)));

    let brief_owner: (Option<i64>, Option<i64>, Option<i64>) = db.query_row(
        "SELECT identity_incarnation,input_evidence_revision,input_evidence_birth_seq
             FROM briefs WHERE agent_id=?1 AND evidence_id='brief-valid'",
        [&identity.agent_id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    assert_eq!(brief_owner, (Some(1), Some(6), Some(2)));

    let tool_owner: (Option<i64>, Option<i64>) = db.query_row(
        "SELECT identity_incarnation,input_evidence_revision
             FROM tool_executions WHERE agent_id=?1 AND evidence_id='tool-hashless'",
        [&identity.agent_id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    assert_eq!(tool_owner, (Some(1), Some(7)));

    let tampered_owner: Option<i64> = db.query_row(
            "SELECT identity_incarnation FROM messages WHERE agent_id=?1 AND evidence_id='msg-tampered'",
            [&identity.agent_id],
            |r| r.get(0),
        )?;
    assert_eq!(tampered_owner, None);

    let remaining_tombstones: Vec<String> = db
        .prepare(
            "SELECT record_id FROM input_evidence_prune_tombstones
                 WHERE agent_id=?1 ORDER BY record_id",
        )?
        .query_map([&identity.agent_id], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    assert_eq!(
        remaining_tombstones,
        vec!["msg-tampered".to_string(), "user-pruned-msg".to_string()]
    );

    for retired in RETIRED_SHADOW_QUALIFICATION_VIEWS
        .iter()
        .chain(RETIRED_SHADOW_QUALIFICATION_TABLES)
    {
        let exists: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name=?1)",
            [retired],
            |r| r.get(0),
        )?;
        assert!(!exists, "retired shadow object {retired} still exists");
    }
    Ok(())
}
