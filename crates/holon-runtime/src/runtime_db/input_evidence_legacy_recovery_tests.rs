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
        tx.commit()?;
    }
    drop(conn);
    let db = RuntimeDb::open_and_migrate(&path, dir.path().join("runtime.lock"))?;
    Ok((dir, db))
}

#[test]
fn startup_recovers_owned_turn_without_qualifying_unbound_turns() -> Result<()> {
    let (dir, db) = legacy()?;
    assert!(db
        .startup_input_recovery_scopes(&["legacy-a".into()])
        .is_err());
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
        Ok(())
    })?;
    let scopes = db.startup_input_recovery_scopes(&[current.agent_id.clone()])?;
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
            assert!(turn.terminal.is_none());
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
