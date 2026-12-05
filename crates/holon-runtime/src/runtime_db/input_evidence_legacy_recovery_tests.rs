use super::*;
use crate::runtime_db::{
    evidence::{upsert_agent_identity_tx, upsert_agent_state_tx},
    migrations::{apply_migration, ensure_migration_table, MIGRATIONS},
    repositories::{committed_turn_record_tx, upsert_turn_record_tx},
};
use crate::types::{AgentKind, AgentOwnership, AgentProfilePreset, AgentState, AgentVisibility};
use rusqlite::Connection;
fn time() -> DateTime<Utc> {
    "2026-10-12T00:00:00Z".parse().unwrap()
}
fn legacy() -> Result<(tempfile::TempDir, RuntimeDb)> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("runtime.sqlite");
    let mut conn = Connection::open(&path)?;
    ensure_migration_table(&conn)?;
    for migration in MIGRATIONS.iter().filter(|m| m.version <= 89) {
        apply_migration(&mut conn, migration)?;
    }
    {
        let tx = conn.transaction()?;
        let mut state = AgentState::new("legacy-a");
        state.turn_index = 1;
        state.current_turn_id = Some("turn-a".into());
        upsert_agent_state_tx(&tx, &state)?;
        let mut turn = TurnRecord::new("legacy-a", "turn-a", 1);
        turn.created_at = time();
        upsert_turn_record_tx(&tx, &turn)?;
        tx.execute("INSERT INTO storage_domains(domain,schema_version,import_status,canonical_source,updated_at) VALUES('context_episode_anchors',1,'complete','db',?1)",[time().to_rfc3339()])?;
        tx.commit()?;
    }
    drop(conn);
    let db = RuntimeDb::open_and_migrate(&path, dir.path().join("runtime.lock"))?;
    Ok((dir, db))
}
#[test]
fn startup_seed_scope_uses_only_episode_namespace_facts() -> Result<()> {
    let (_dir, db) = legacy()?;
    db.transaction(|tx| {
        tx.execute_batch("DROP TABLE IF EXISTS input_evidence_captures")?;
        let scope = legacy_seed_recovery_scope_tx(tx, "legacy-a")?;
        assert_eq!(scope.agent_id, "legacy-a");
        assert_eq!(scope.source_kind, "upgrade_unbound");
        assert!(!scope.seed_id.is_empty());
        assert_eq!(scope, legacy_seed_recovery_scope_tx(tx, "legacy-a")?);
        assert!(legacy_seed_recovery_scope_tx(tx, "agent-without-seed")
            .unwrap_err()
            .is::<NeedsLegacyRecoveryPreparation>());
        Ok(())
    })
}

#[test]
fn startup_seed_scope_rejects_later_binding_and_changed_boundary() -> Result<()> {
    let (_dir, db) = legacy()?;
    db.transaction(|tx| {
        let scope = legacy_seed_recovery_scope_tx(tx, "legacy-a")?;
        tx.execute("UPDATE runtime_metadata SET value='other-boundary' WHERE key='episode_continuity/v1/upgrade_boundary'", [])?;
        assert!(legacy_seed_recovery_scope_tx(tx, "legacy-a").is_err());
        tx.execute("UPDATE runtime_metadata SET value=?1 WHERE key='episode_continuity/v1/upgrade_boundary'", [&scope.boundary_id])?;
        let identity = AgentIdentityRecord::new(
            "legacy-a",
            AgentKind::Named,
            AgentVisibility::Public,
            AgentOwnership::SelfOwned,
            AgentProfilePreset::PublicNamed,
            None,
            None,
        );
        assert!(crate::runtime_db::episode_snapshot::bind_unbound_episode_continuity_tx(tx, &identity, time())?);
        upsert_agent_identity_tx(tx, &identity)?;
        assert!(legacy_seed_recovery_scope_tx(tx, "legacy-a").is_err());
        assert_eq!(canonical_input::revision_on(tx, &InputEvidenceScope {
            agent_id: "legacy-a".into(),
            identity_incarnation: identity.incarnation,
        }, &Key::new(Family::Turn, "turn-a"))?, None);
        Ok(())
    })
}

#[test]
fn startup_recovers_owned_turn_without_qualifying_unbound_turns() -> Result<()> {
    let (dir, db) = legacy()?;
    let current = InputEvidenceScope {
        agent_id: "current-agent".into(),
        identity_incarnation: 1,
    };
    let current_key = Key::new(Family::Turn, "current-turn");
    db.transaction(|tx| {
        let identity = AgentIdentityRecord::new(
            &current.agent_id,
            AgentKind::Named,
            AgentVisibility::Public,
            AgentOwnership::SelfOwned,
            AgentProfilePreset::PublicNamed,
            None,
            None,
        );
        upsert_agent_identity_tx(tx, &identity)?;
        upsert_agent_state_tx(tx, &AgentState::new(&current.agent_id))?;
        upsert_turn_record_tx(tx, &TurnRecord::new(&current.agent_id, &current_key.id, 1))?;
        let turn = committed_turn_record_tx(tx, &current.agent_id, &current_key.id)?.record;
        register_committed_input_evidence_tx(tx, &current, &[CanonicalInputEvidence::Turn(turn)])?;
        // This turn arrived after seed capture. It must not block recovery of
        // the other agent or acquire a generation.
        upsert_turn_record_tx(tx, &TurnRecord::new("legacy-a", "late-turn", 2))?;
        tx.execute_batch(
            "DROP VIEW IF EXISTS input_evidence_seed_membership;
             DROP TABLE IF EXISTS input_evidence_current;
             DROP TABLE IF EXISTS input_evidence_captures;
             DROP TABLE IF EXISTS input_evidence_seed_recovery_current;",
        )?;
        Ok(())
    })?;
    let scopes =
        db.startup_input_recovery_scopes(&["legacy-a".into(), current.agent_id.clone()])?;
    let lease_path = dir.path().join("startup-maintenance.lock");
    let lease = RuntimeDbLock::try_lock(&lease_path)?;
    let handoff = tokio::sync::Mutex::new(());
    let guard = handoff.try_lock()?;
    let admission =
        ExclusiveStartupInputRecovery::for_pre_activation_host(&db, &lease, &lease_path, &guard)?;
    let recovered =
        db.recover_interrupted_runtime_state_at_startup_in_scopes(&scopes, &admission)?;
    assert!(recovered
        .input_deltas
        .iter()
        .any(|(scope, delta)| scope == &current
            && delta.records.iter().any(|record| {
                record.locator.key == current_key && record.locator.revision == 2
            })));
    db.transaction(|tx| {
        for id in ["turn-a", "late-turn"] {
            let turn = committed_turn_record_tx(tx, "legacy-a", id)?.record;
            assert!(turn.terminal.is_some());
            let generation: Option<u64> = tx.query_row(
                "SELECT identity_incarnation FROM turn_records WHERE turn_id=?1",
                [id],
                |row| row.get(0),
            )?;
            assert_eq!(generation, None);
        }
        Ok(())
    })
}
