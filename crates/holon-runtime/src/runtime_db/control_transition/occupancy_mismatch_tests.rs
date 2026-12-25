//! Control-plane regression coverage for legacy occupancy references (#5836 / #5845).
//!
//! After #5845 removes the legacy occupancy consistency check from
//! `control_transition`, both `Stop` and `Start` never read or mutate
//! `workspace_occupancies` and produce identical decisions across empty,
//! stale/mismatched, missing, and corrupt/undecodable rows.

use super::*;
use crate::runtime_db::evidence::upsert_workspace_occupancy_tx;
use crate::types::WorkspaceOccupancyRecord;

const DAMAGES: [&str; 5] = ["holder", "released", "root", "missing", "corrupt"];

fn seed_occupied_idle(f: &Fixture) {
    let entry = ActiveWorkspaceEntry {
        workspace_id: "workspace-1".into(),
        workspace_anchor: "/original".into(),
        execution_root_id: "root-1".into(),
        execution_root: "/original".into(),
        projection_kind: WorkspaceProjectionKind::GitWorktreeRoot,
        access_mode: WorkspaceAccessMode::ExclusiveWrite,
        cwd: "/original".into(),
        occupancy_id: Some("occupancy-1".into()),
        projection_metadata: None,
    };
    let occupancy = WorkspaceOccupancyRecord {
        occupancy_id: "occupancy-1".into(),
        execution_root_id: "root-1".into(),
        workspace_id: "workspace-1".into(),
        holder_agent_id: f.key.agent_id.clone(),
        access_mode: WorkspaceAccessMode::ExclusiveWrite,
        acquired_at: f.time,
        released_at: None,
    };
    f.db.transaction(|tx| {
        let mut state = f.db_state(tx)?;
        assert_eq!(state.status, AgentStatus::AwakeIdle);
        state.active_workspace_entry = Some(entry.clone());
        upsert_workspace_occupancy_tx(tx, &occupancy)?;
        upsert_agent_state_tx(tx, &state)
    })
    .unwrap();
}

fn damage_occupancy(f: &Fixture, damage: &str) {
    let connection = f.db.connection().unwrap();
    let statement = match damage {
        "holder" => connection.execute(
            "UPDATE workspace_occupancies SET holder_agent_id='other-agent', \
             payload_json=json_set(payload_json,'$.holder_agent_id','other-agent') \
             WHERE occupancy_id='occupancy-1'",
            [],
        ),
        "released" => connection.execute(
            "UPDATE workspace_occupancies SET released_at='2026-10-13T00:00:01Z', \
             payload_json=json_set(payload_json,'$.released_at','2026-10-13T00:00:01Z') \
             WHERE occupancy_id='occupancy-1'",
            [],
        ),
        "root" => connection.execute(
            "UPDATE workspace_occupancies SET execution_root_id='root-other', \
             payload_json=json_set(payload_json,'$.execution_root_id','root-other') \
             WHERE occupancy_id='occupancy-1'",
            [],
        ),
        "missing" => connection.execute(
            "DELETE FROM workspace_occupancies WHERE occupancy_id='occupancy-1'",
            [],
        ),
        "corrupt" => connection.execute(
            "UPDATE workspace_occupancies SET payload_json='{not-valid-json' \
             WHERE occupancy_id='occupancy-1'",
            [],
        ),
        other => unreachable!("unknown damage {other}"),
    };
    statement.unwrap();
}

#[test]
fn idle_stop_succeeds_on_every_classified_occupancy_mismatch() {
    for damage in DAMAGES {
        let f = Fixture::new();
        seed_occupied_idle(&f);
        damage_occupancy(&f, damage);

        let before_raw: Option<String> =
            f.db.connection()
                .unwrap()
                .query_row(
                    "SELECT payload_json FROM workspace_occupancies \
                 WHERE occupancy_id='occupancy-1'",
                    [],
                    |row| row.get(0),
                )
                .ok();

        let command = f.command(ControlAction::Stop);
        let ControlCommit::Applied { receipt, delta } = f.db.commit_control(&command).unwrap()
        else {
            panic!("{damage}: idle Stop was not applied")
        };
        assert_eq!(delta.state.status, AgentStatus::Stopped);
        assert!(
            delta.state.active_workspace_entry.is_none(),
            "{damage}: stale entry survived the Stop"
        );
        assert!(
            receipt.outcome.released_occupancy_id.is_none(),
            "{damage}: a legacy occupancy was reported released"
        );

        // Pre-existing occupancy row (including corrupt JSON) must stay untouched.
        let after_raw: Option<String> =
            f.db.connection()
                .unwrap()
                .query_row(
                    "SELECT payload_json FROM workspace_occupancies \
                 WHERE occupancy_id='occupancy-1'",
                    [],
                    |row| row.get(0),
                )
                .ok();
        assert_eq!(after_raw, before_raw, "{damage}: occupancy row mutated");

        let after = f.db.load_control_snapshot(&f.key).unwrap();
        assert_eq!(after.state.status, AgentStatus::Stopped);
        assert!(after.state.active_workspace_entry.is_none());
    }
}

#[test]
fn running_stop_succeeds_on_a_missing_occupancy_record() {
    for damage in ["missing", "corrupt"] {
        let f = Fixture::new();
        f.seed_all();
        damage_occupancy(&f, damage);
        let command = f.command(ControlAction::Stop);
        let ControlCommit::Applied { receipt, delta } = f.db.commit_control(&command).unwrap()
        else {
            panic!("{damage}: running Stop was not applied")
        };
        assert_eq!(delta.state.status, AgentStatus::Stopped);
        assert!(delta.state.active_workspace_entry.is_none());
        assert!(receipt.outcome.released_occupancy_id.is_none());
        let queued: usize =
            f.db.connection()
                .unwrap()
                .query_row(
                    "SELECT COUNT(*) FROM queue_entries \
                 WHERE agent_id=?1 AND status='queued'",
                    [&f.key.agent_id],
                    |row| row.get(0),
                )
                .unwrap();
        assert_eq!(queued, 0, "{damage}: queued input survived the Stop");
    }
}

#[test]
fn start_ignores_stale_missing_and_corrupt_occupancy_rows() {
    // #5845: legacy occupancy validation on Start is retired; Start produces
    // identical decisions regardless of empty/stale/corrupt `workspace_occupancies`.
    for damage in DAMAGES {
        let f = Fixture::new();
        seed_occupied_idle(&f);
        f.db.transaction(|tx| {
            let mut state = f.db_state(tx)?;
            state.status = AgentStatus::Stopped;
            upsert_agent_state_tx(tx, &state)
        })
        .unwrap();
        damage_occupancy(&f, damage);
        let command = f.command(ControlAction::Start);
        let ControlCommit::Applied { receipt, delta } = f.db.commit_control(&command).unwrap()
        else {
            panic!("{damage}: Start was not applied")
        };
        assert_eq!(delta.state.status, AgentStatus::AwakeIdle, "{damage}");
        assert!(receipt.outcome.released_occupancy_id.is_none(), "{damage}");
    }
}

#[test]
fn normal_running_and_idle_stop_release_a_consistent_occupancy() {
    // #5844/#5845: Stop clears legacy active_workspace_entry cleanly while never
    // reading or mutating `workspace_occupancies`.
    let running = Fixture::new();
    running.seed_all();
    let command = running.command(ControlAction::Stop);
    let ControlCommit::Applied { receipt, delta } = running.db.commit_control(&command).unwrap()
    else {
        panic!("running Stop was not applied")
    };
    assert_eq!(delta.state.status, AgentStatus::Stopped);
    assert!(delta.state.active_workspace_entry.is_none());
    assert!(receipt.outcome.released_occupancy_id.is_none());

    let idle = Fixture::new();
    seed_occupied_idle(&idle);
    let command = idle.command(ControlAction::Stop);
    let ControlCommit::Applied { receipt, delta } = idle.db.commit_control(&command).unwrap()
    else {
        panic!("idle Stop was not applied")
    };
    assert_eq!(delta.state.status, AgentStatus::Stopped);
    assert!(delta.state.active_workspace_entry.is_none());
    assert!(receipt.outcome.released_occupancy_id.is_none());
    // Pre-existing legacy row remains untouched (neither mutated nor deleted).
    let stored: WorkspaceOccupancyRecord = idle
        .db
        .connection()
        .unwrap()
        .query_row(
            "SELECT payload_json FROM workspace_occupancies \
             WHERE occupancy_id='occupancy-1'",
            [],
            |row| {
                let payload: String = row.get(0)?;
                Ok(serde_json::from_str(&payload).expect("valid occupancy payload"))
            },
        )
        .unwrap();
    assert!(stored.released_at.is_none());
}
