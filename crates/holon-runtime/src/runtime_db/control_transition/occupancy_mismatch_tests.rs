//! Control-plane occupancy mismatch classification (issue #5836).
//!
//! A stale `active_workspace_entry` occupancy reference must keep an idle
//! agent stoppable while every other Control action fails closed with a
//! redacted, classified reason.

use super::*;
use crate::runtime_db::evidence::upsert_workspace_occupancy_tx;

const DAMAGES: [(&str, ControlOccupancyMismatch); 4] = [
    ("holder", ControlOccupancyMismatch::Holder),
    ("released", ControlOccupancyMismatch::ReleasedButReferenced),
    ("root", ControlOccupancyMismatch::RootOrWorkspace),
    ("missing", ControlOccupancyMismatch::Missing),
];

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
        other => unreachable!("unknown damage {other}"),
    };
    statement.unwrap();
}

#[test]
fn idle_stop_succeeds_on_every_classified_occupancy_mismatch() {
    for (damage, expected) in DAMAGES {
        let f = Fixture::new();
        seed_occupied_idle(&f);
        damage_occupancy(&f, damage);

        let snapshot = f.db.load_control_snapshot(&f.key).unwrap();
        assert!(
            snapshot.workspace_occupancy.is_none(),
            "{damage}: carried a mismatched occupancy"
        );
        assert_eq!(
            snapshot.workspace_occupancy_mismatch,
            Some(expected),
            "{damage}: misclassified"
        );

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
        assert!(delta.workspace_occupancy.is_none());
        assert!(
            receipt.outcome.released_occupancy_id.is_none(),
            "{damage}: a mismatched occupancy was released"
        );

        // A mismatched occupancy row must stay untouched.
        if damage != "missing" {
            let stored: Option<String> =
                f.db.connection()
                    .unwrap()
                    .query_row(
                        "SELECT payload_json FROM workspace_occupancies \
                     WHERE occupancy_id='occupancy-1'",
                        [],
                        |row| row.get(0),
                    )
                    .ok();
            assert!(stored.is_some(), "{damage}: occupancy row deleted");
        }

        let after = f.db.load_control_snapshot(&f.key).unwrap();
        assert_eq!(after.state.status, AgentStatus::Stopped);
        assert!(after.state.active_workspace_entry.is_none());
        assert!(after.workspace_occupancy.is_none());
        assert!(
            after.workspace_occupancy_mismatch.is_none(),
            "{damage}: mismatch survived the cleared reference"
        );
    }
}

#[test]
fn running_stop_succeeds_on_a_missing_occupancy_record() {
    let f = Fixture::new();
    f.seed_all();
    damage_occupancy(&f, "missing");
    let command = f.command(ControlAction::Stop);
    let ControlCommit::Applied { receipt, delta } = f.db.commit_control(&command).unwrap() else {
        panic!("running Stop was not applied")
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
    assert_eq!(queued, 0, "queued input survived the Stop");
}

#[test]
fn non_stop_actions_fail_closed_with_the_classified_mismatch() {
    for (damage, expected) in DAMAGES {
        let f = Fixture::new();
        seed_occupied_idle(&f);
        damage_occupancy(&f, damage);
        let error = prepare_control(f.input(ControlAction::Start)).unwrap_err();
        let classified = error
            .downcast_ref::<ControlOccupancyMismatch>()
            .expect("error is not the classified mismatch");
        assert_eq!(*classified, expected, "{damage}: misclassified");
    }
}

#[test]
fn normal_running_and_idle_stop_release_a_consistent_occupancy() {
    // #5844 cutover: Stop clears active_workspace_entry cleanly while stopping all
    // writes/updates to the legacy `workspace_occupancies` table.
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
    assert!(delta.workspace_occupancy.is_none());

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
    assert!(delta.workspace_occupancy.is_none());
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
