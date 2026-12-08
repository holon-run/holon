use super::*;
use crate::runtime::resident_scheduling::SchedulingKey;
use crate::runtime_db::scheduling_snapshot::SchedulingSnapshotError;
use crate::{
    config::StateMemoryLimits,
    runtime_db::{
        evidence::{upsert_agent_identity_tx, upsert_agent_state_tx},
        migrations::{apply_migration, ensure_migration_table, MIGRATIONS},
        scheduling_snapshot::prepare_scheduling_domain_snapshot_tx,
        RuntimeDb,
    },
    types::{
        AgentIdentityRecord, AgentKind, AgentOwnership, AgentProfilePreset, AgentState,
        AgentVisibility,
    },
};
use anyhow::Context;
use rusqlite::Connection;
use std::collections::BTreeSet;

fn fixture() -> Result<(
    tempfile::TempDir,
    RuntimeDb,
    InputEvidenceScope,
    AgentState,
    InputEvidenceBudgetLedger,
)> {
    let home = tempfile::tempdir()?;
    let path = home.path().join("runtime.sqlite");
    let scope = InputEvidenceScope {
        agent_id: "input-scheduling-selector".into(),
        identity_incarnation: 1,
    };
    let state = AgentState::new(&scope.agent_id);
    let mut connection = Connection::open(&path)?;
    ensure_migration_table(&connection)?;
    for migration in MIGRATIONS.iter().filter(|m| m.version <= 89) {
        apply_migration(&mut connection, migration)?;
    }
    let tx = connection.transaction()?;
    let identity = AgentIdentityRecord::new(
        &scope.agent_id,
        AgentKind::Named,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    upsert_agent_identity_tx(&tx, &identity)?;
    upsert_agent_state_tx(&tx, &state)?;
    tx.commit()?;
    drop(connection);
    let db = RuntimeDb::open_and_migrate(&path, home.path().join("runtime.lock"))?;
    let ledger = InputEvidenceBudgetLedger::new(StateMemoryLimits::default())?;
    let request = SchedulingDomainLoadRequest {
        capture: SchedulingCaptureRequest::current(),
        record_limit: 4096,
        byte_limit: 16 * 1024 * 1024,
    };
    drop(
        db.transaction(|tx| prepare_scheduling_domain_snapshot_tx(tx, &scope, &request, &ledger))?,
    );
    Ok((home, db, scope, state, ledger))
}

fn input_request(
    records: usize,
    bytes: usize,
) -> crate::runtime_db::input_evidence_snapshot::InputEvidenceLoadRequest {
    crate::runtime_db::input_evidence_snapshot::InputEvidenceLoadRequest {
        query: None,
        mandatory_roots: BTreeSet::new(),
        windows: vec![],
        interrupted_sources: Default::default(),
        selected_completion_brief_ids: Default::default(),
        record_limit: records,
        byte_limit: bytes,
    }
}

#[test]
fn input_scheduling_selector_rejects_corrupt_saved_coverage_without_quota() -> Result<()> {
    let (_home, db, scope, state, ledger) = fixture()?;
    // Deliberate saved metadata corruption: loader validation must reject it.
    db.connection()?.execute(
        "UPDATE scheduling_domain_current SET revision=revision+1 WHERE agent_id=?1",
        [&scope.agent_id],
    )?;
    let before: (u64, String) = db.connection()?.query_row(
        "SELECT revision,coverage_json FROM scheduling_domain_current WHERE agent_id=?1",
        [&scope.agent_id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    for (records, bytes, keys) in [(16, 16 * 1024 * 1024, 3), (4096, 4096, 1)] {
        let capture = SchedulingCaptureRequest {
            include_live: false,
            history_limit: 0,
            required_keys: (0..keys)
                .map(|i| {
                    SchedulingKey::new(
                        crate::runtime::resident_scheduling::SchedulingFamily::Timer,
                        format!("{i}-{}", "x".repeat(8192)),
                    )
                })
                .collect(),
        };
        let request = input_request(records, bytes);
        let result = db.transaction(|tx| {
            crate::runtime_db::input_preparation::prepare_input_with_scheduling_tx(
                tx, &scope, &state, &request, 12, &ledger, &capture,
            )
        });
        let error = result
            .err()
            .context("over-budget owned selector accepted")?;
        assert!(
            !matches!(
                error.downcast_ref::<SchedulingSnapshotError>(),
                Some(SchedulingSnapshotError::ResourceExhausted(
                    "Input-owned Scheduling selector"
                ))
            ),
            "{error:#}"
        );
        let after: (u64, String) = db.connection()?.query_row(
            "SELECT revision,coverage_json FROM scheduling_domain_current WHERE agent_id=?1",
            [&scope.agent_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        assert_eq!(before, after);
    }
    Ok(())
}
