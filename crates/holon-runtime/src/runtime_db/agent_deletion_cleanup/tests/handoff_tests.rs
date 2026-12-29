use super::*;
use crate::runtime::workspace::usage::WORKSPACE_ROOT_LOADS;
use holon_domain::{
    execution_types::WorkspaceProjectionKind, AgentForceDeleteAudit, ForceDeleteDispositionSummary,
    WorktreeArtifactMetadata, WorktreeGeneration, WorktreeProvenance,
};
use std::{
    cell::RefCell,
    sync::{Arc, Barrier},
    time::{Duration, Instant},
};

fn handoff_fixture(
    owned: usize,
    registrations: usize,
) -> Result<(tempfile::TempDir, RuntimeDb, AgentDeletionJob)> {
    let (dir, db) = fixture()?;
    let now = Utc::now();
    let root_id = |i| format!("git_worktree_root:ws:{i}");
    db.transaction(|tx| {
        let mut target = AgentState::new("a");
        target.attached_workspaces.push("ws".into());
        upsert_agent_state_tx(tx, &target)?;
        for i in 0..registrations {
            let owner = if i < owned { "a" } else { "b" };
            let entry = ExecutionRootEntry {
                execution_root_id: root_id(i),
                workspace_id: "ws".into(),
                filesystem_path: dir.path().join(format!("checkout-{i}")),
                root_kind: WorkspaceProjectionKind::GitWorktreeRoot,
                worktree: Some(WorktreeArtifactMetadata {
                    provenance: WorktreeProvenance::RuntimeCreated,
                    registered_by_agent_id: Some(owner.into()),
                    registered_by_incarnation: Some(1),
                    authorized_agent_ids: vec![owner.into()],
                    branch: None,
                    branch_ref: None,
                    head_commit: None,
                    detached: true,
                    requested_base_ref: None,
                    resolved_base_commit: None,
                    git_common_dir: None,
                    git_dir: None,
                    generation: Some(WorktreeGeneration {
                        token: format!("gen-{i}"),
                        checkout_birth: now,
                        repository_birth: now,
                    }),
                    removal_intent: None,
                    last_cleanup: None,
                    availability: None,
                }),
                created_at: now,
                removed_at: None,
            };
            holon_storage::evidence::upsert_execution_root_entry_unchecked_tx(tx, &entry)?;
        }
        Ok(())
    })?;
    fence(&db)?;
    let mut job = db.agent_deletions().latest_for_agent("a")?.unwrap();
    settle_execution(&db, "a", 1, Utc::now())?;
    job.status = AgentDeletionStatus::Running;
    job.phase = AgentDeletionPhase::Workspace;
    job.force_delete_audit = Some(AgentForceDeleteAudit {
        command_leases: Default::default(),
        event_kind: "agent_force_delete_requested".into(),
        deletion_id: job.deletion_id.clone(),
        control_principal: "test".into(),
        declared_caller_agent_id: None,
        target_agent_id: "a".into(),
        target_incarnation: 1,
        reason: "test".into(),
        requested_at: now,
        original_sleeping_until: None,
        cascade_supervised_children: false,
        cascade_descendants: vec![],
        disposition_summary: ForceDeleteDispositionSummary {
            external_root_ids: (0..owned).map(root_id).collect(),
            ..Default::default()
        },
    });
    db.agent_deletions().update(&job)?;
    Ok((dir, db, job))
}

#[test]
fn queued_handoff_sees_peer_selection_and_replays_without_duplicate_resources() -> Result<()> {
    use holon_domain::{execution_types::WorkspaceAccessMode, ActiveWorkspaceEntry};
    let (_dir, db, job) = handoff_fixture(2, 3)?;
    let root = db
        .execution_root_entries()
        .get("git_worktree_root:ws:1")?
        .unwrap();
    let mut peer = AgentState::new("b");
    peer.attached_workspaces.push("ws".into());
    peer.active_workspace_entry = Some(ActiveWorkspaceEntry {
        workspace_id: "ws".into(),
        workspace_anchor: root.filesystem_path.clone(),
        execution_root_id: root.execution_root_id.clone(),
        execution_root: root.filesystem_path.clone(),
        projection_kind: root.root_kind,
        access_mode: WorkspaceAccessMode::SharedRead,
        cwd: root.filesystem_path,
        occupancy_id: None,
        projection_metadata: None,
    });
    // Commit a peer selection after fencing, ahead of the handoff writer.
    let ready = Barrier::new(2);
    std::thread::scope(|scope| -> Result<()> {
        let peer_write = scope.spawn(|| {
            db.transaction_once(|tx| {
                ready.wait();
                upsert_agent_state_tx(tx, &peer)
            })
        });
        ready.wait();
        let outcome = handoff::transfer(&db, &job)?;
        peer_write.join().unwrap()?;
        assert!(matches!(
            outcome,
            handoff::HandoffOutcome::Completed {
                foreign_workspace: true,
                ..
            }
        ));
        Ok(())
    })?;
    handoff::transfer(&db, &job)?;
    let conn = db.connection()?;
    let mut stmt = conn.prepare(
        "SELECT execution_root_id, reason FROM deletion_resources ORDER BY execution_root_id",
    )?;
    let resources = stmt
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    assert_eq!(
        resources,
        vec![
            ("git_worktree_root:ws:0".into(), None),
            (root.execution_root_id, Some("shared".into()))
        ]
    );
    Ok(())
}

#[test]
fn handoff_final_write_failure_rolls_back_and_retries() -> Result<()> {
    let (_dir, db, job) = handoff_fixture(2, 2)?;
    let conn = db.connection()?;
    conn.execute_batch(
        "CREATE TRIGGER reject_marker BEFORE UPDATE OF handed_off_at ON deletion_handoffs
        BEGIN SELECT RAISE(ABORT, 'reject handoff marker'); END;",
    )?;
    let error = handoff::transfer(&db, &job)
        .err()
        .expect("marker update must fail");
    assert!(
        format!("{error:#}").contains("reject handoff marker"),
        "{error:#}"
    );
    assert_eq!(
        conn.query_row("SELECT count(*) FROM deletion_resources", [], |r| r
            .get::<_, usize>(0))?,
        0
    );
    let root = db
        .execution_root_entries()
        .get("git_worktree_root:ws:0")?
        .unwrap();
    assert_eq!(root.worktree.unwrap().authorized_agent_ids, ["a"]);
    conn.execute_batch("DROP TRIGGER reject_marker")?;
    handoff::transfer(&db, &job)?;
    assert_eq!(
        conn.query_row("SELECT count(*) FROM deletion_resources", [], |r| r
            .get::<_, usize>(0))?,
        2
    );
    Ok(())
}

struct Probe {
    start: Arc<Barrier>,
    marks: Vec<(&'static str, Instant)>,
}

thread_local! {
    static PROBE: RefCell<Option<Probe>> = const { RefCell::new(None) };
}

pub(in crate::runtime_db::agent_deletion_cleanup) fn mark(phase: &'static str) {
    PROBE.with_borrow_mut(|probe| {
        if let Some(probe) = probe {
            if probe.marks.is_empty() {
                probe.start.wait();
            }
            probe.marks.push((phase, Instant::now()));
        }
    });
}

#[test]
fn handoff_loads_registrations_once_across_audit_and_owner_checks() -> Result<()> {
    let (_dir, db, job) = handoff_fixture(16, 256)?;
    WORKSPACE_ROOT_LOADS.set(0);
    handoff::transfer(&db, &job)?;
    assert_eq!(WORKSPACE_ROOT_LOADS.get(), 1);
    Ok(())
}

#[test]
#[ignore = "wall-clock contention benchmark; run alone with --ignored --nocapture --test-threads=1"]
fn multi_root_handoff_writer_contention() -> Result<()> {
    const WRITERS: usize = 20;
    const ROOTS: usize = 64;
    let (_dir, db, job) = handoff_fixture(ROOTS, 2000)?;
    WORKSPACE_ROOT_LOADS.set(0);
    db.connection()?
        .execute_batch("CREATE TABLE probe(id INTEGER PRIMARY KEY)")?;
    let start = Arc::new(Barrier::new(WRITERS + 1));
    PROBE.set(Some(Probe {
        start: start.clone(),
        marks: Vec::new(),
    }));
    let mut waits = std::thread::scope(|scope| -> Result<Vec<Duration>> {
        let mut writers = Vec::new();
        for _ in 0..WRITERS {
            writers.push(scope.spawn(|| {
                start.wait();
                let queued = Instant::now();
                db.transaction(|tx| {
                    let wait = queued.elapsed();
                    tx.execute("INSERT INTO probe DEFAULT VALUES", [])?;
                    Ok(wait)
                })
            }));
        }
        handoff::transfer(&db, &job)?;
        mark("committed");
        writers.into_iter().map(|w| w.join().unwrap()).collect()
    })?;
    let marks = PROBE.take().unwrap().marks;
    let hold = marks.last().unwrap().1 - marks[0].1;
    let mut stages = BTreeMap::<_, Vec<Duration>>::new();
    for pair in marks.windows(2) {
        stages
            .entry(pair[0].0)
            .or_default()
            .push(pair[1].1 - pair[0].1);
    }
    for (phase, samples) in &stages {
        eprintln!(
            "{phase}: n={} total={:?} max={:?}",
            samples.len(),
            samples.iter().sum::<Duration>(),
            samples.iter().max().unwrap()
        );
    }
    waits.sort();
    eprintln!(
        "hold={hold:?} queue p95={:?} max={:?} registration scans={}",
        waits[WRITERS * 95 / 100 - 1],
        waits[WRITERS - 1],
        WORKSPACE_ROOT_LOADS.get()
    );
    assert_eq!(stages["audit_usage"].len(), ROOTS);
    assert_eq!(stages["owner_usage"].len(), ROOTS);
    assert_eq!(WORKSPACE_ROOT_LOADS.get(), 1);
    assert!(waits[WRITERS - 1] < Duration::from_secs(1));
    Ok(())
}
