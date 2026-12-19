use super::*;
use crate::types::{
    AgentDeletionJob, AgentDeletionPhase, AgentDeletionResolution, AgentDeletionStatus,
    ExecutionRootEntry, WorkspaceOccupancyRecord,
};
use std::path::Path;

struct Stop {
    _home: tempfile::TempDir,
    git: tempfile::TempDir,
    host: RuntimeHost,
    root: ExecutionRootEntry,
    job: AgentDeletionJob,
    incarnation: u64,
    occupancy: WorkspaceOccupancyRecord,
}

#[tokio::test]
async fn workspace_resume_rejects_bad_scope_occupancy_and_ambiguity_without_writes() {
    let stop = Stop::new().await;
    let db = stop.host.runtime_db();
    for (field, message) in [
        ("incarnation", "scope"),
        ("deletion_id", "unknown deletion"),
        ("execution_root_id", "unknown registration"),
    ] {
        let mut bad = serde_json::to_value(stop.decision()).unwrap();
        bad["resume_workspace"][field] = if field == "incarnation" {
            99.into()
        } else {
            "unknown".into()
        };
        stop.reject(serde_json::from_value(bad).unwrap(), message)
            .await;
    }
    let mut other = stop.root.clone();
    other.execution_root_id = "unrelated".into();
    other.filesystem_path = stop.git.path().join("unrelated");
    db.execution_root_entries().upsert(&other).unwrap();
    stop.reject(
        AgentDeletionResolution::ResumeWorkspace {
            incarnation: stop.incarnation,
            deletion_id: stop.job.deletion_id.clone(),
            execution_root_id: other.execution_root_id.clone(),
        },
        "sole remaining",
    )
    .await;

    for (acquired_at, released_at, message) in [
        (
            stop.root.created_at,
            stop.occupancy.released_at,
            "pre-registration",
        ),
        (
            stop.occupancy.acquired_at,
            Some(stop.job.updated_at + chrono::Duration::seconds(1)),
            "pre-registration",
        ),
        (
            stop.occupancy.acquired_at,
            Some(stop.job.created_at - chrono::Duration::nanoseconds(1)),
            "pre-registration",
        ),
        (stop.occupancy.acquired_at, None, "occup"),
    ] {
        db.workspace_occupancies()
            .upsert(&WorkspaceOccupancyRecord {
                acquired_at,
                released_at,
                ..stop.occupancy.clone()
            })
            .unwrap();
        stop.reject(stop.decision(), message).await;
    }
    db.workspace_occupancies().upsert(&stop.occupancy).unwrap();
    db.workspace_occupancies()
        .upsert(&WorkspaceOccupancyRecord {
            occupancy_id: "second".into(),
            execution_root_id: other.execution_root_id,
            ..stop.occupancy.clone()
        })
        .unwrap();
    stop.reject(stop.decision(), "sole remaining").await;
}

#[tokio::test]
async fn workspace_resume_requires_fresh_inventory_and_no_registration_conflict() {
    let stop = Stop::new().await;
    let repo = stop.git.path().join("repo");
    let path = &stop.root.filesystem_path;
    git(
        &repo,
        &["worktree", "add", path.to_str().unwrap(), "legacy"],
    );
    stop.reject(stop.decision(), "absence").await;
    let metadata = register_deletion_worktree_fixture(
        &stop.host,
        &stop
            .host
            .agent_identity_record(&stop.job.agent_id)
            .unwrap()
            .unwrap(),
        &repo,
        path,
    );
    std::fs::rename(path, stop.git.path().join("moved")).unwrap();
    stop.reject(stop.decision(), "Git inventory").await;
    std::fs::rename(&repo, stop.git.path().join("unavailable")).unwrap();
    stop.reject(stop.decision(), "Git inventory").await;
    let mut updated = stop.root.clone();
    updated.worktree = metadata.worktree;
    let db = stop.host.runtime_db();
    db.execution_root_entries().upsert(&updated).unwrap();
    stop.reject(stop.decision(), "owner or authorization").await;
    let tree = updated.worktree.as_mut().unwrap();
    tree.registered_by_agent_id = None;
    tree.registered_by_incarnation = None;
    tree.authorized_agent_ids.clear();
    tree.removal_intent = Some("explicit:unsettled".into());
    db.execution_root_entries().upsert(&updated).unwrap();
    stop.reject(stop.decision(), "pending removal").await;
}

fn git(path: &Path, args: &[&str]) -> Vec<u8> {
    let output = std::process::Command::new("git")
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
        .args(args)
        .current_dir(path)
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", output.stderr);
    output.stdout
}

impl Stop {
    async fn new() -> Self {
        let (_home, host) = test_host();
        let child = retained_cleanup_fixture(&host, "legacy-holder");
        let db = host.runtime_db();
        let dir = tempdir().unwrap();
        let repo = dir.path().join("repo");
        let checkout = dir.path().join("checkout");
        git(dir.path(), &["init", "-q", "repo"]);
        git(&repo, &["commit", "--allow-empty", "-q", "-m", "base"]);
        git(
            &repo,
            &[
                "worktree",
                "add",
                "-b",
                "legacy",
                checkout.to_str().unwrap(),
            ],
        );
        let acquired_at = Utc::now();
        let mut root = register_deletion_worktree_fixture(&host, &child, &repo, &checkout);
        root.worktree = None;
        db.execution_root_entries().upsert(&root).unwrap();
        let occupancy = WorkspaceOccupancyRecord {
            occupancy_id: "occ-before-registration".into(),
            execution_root_id: root.execution_root_id.clone(),
            workspace_id: root.workspace_id.clone(),
            holder_agent_id: child.agent_id.clone(),
            access_mode: crate::system::WorkspaceAccessMode::ExclusiveWrite,
            acquired_at,
            released_at: None,
        };
        db.workspace_occupancies().upsert(&occupancy).unwrap();
        git(&repo, &["worktree", "remove", checkout.to_str().unwrap()]);
        let (_, initial, _) = host
            .begin_public_agent_deletion(&child.agent_id, false, "operator")
            .await
            .unwrap();
        // Workspace resume belongs to legacy (pre-v142) jobs. Versioned jobs
        // hand off workspace authority atomically and complete without parking.
        super::use_legacy_deletion_policy(&host, &initial.deletion_id);
        host.execute_deletion_job(initial.clone())
            .await
            .unwrap_err();
        let job = db
            .agent_deletions()
            .latest_for_agent(&child.agent_id)
            .unwrap()
            .unwrap();
        assert_eq!(job.deletion_id, initial.deletion_id);
        assert_eq!(job.phase, AgentDeletionPhase::Workspace);
        assert_eq!(job.status, AgentDeletionStatus::NeedsAttention);
        let occupancy = db
            .workspace_occupancies()
            .latest_all()
            .unwrap()
            .into_iter()
            .find(|o| o.occupancy_id == occupancy.occupancy_id)
            .unwrap();
        assert!(occupancy.released_at.is_some());
        Self {
            _home,
            host,
            root,
            job,
            incarnation: child.incarnation,
            occupancy,
            git: dir,
        }
    }

    fn decision(&self) -> AgentDeletionResolution {
        AgentDeletionResolution::ResumeWorkspace {
            incarnation: self.incarnation,
            deletion_id: self.job.deletion_id.clone(),
            execution_root_id: self.root.execution_root_id.clone(),
        }
    }

    async fn resume(&self) -> AgentDeletionJob {
        self.host
            .resolve_agent_deletion(&self.job.agent_id, self.decision(), "fixture-operator")
            .await
            .unwrap()
            .1
    }

    async fn reject(&self, decision: AgentDeletionResolution, expected: &str) {
        let db = self.host.runtime_db();
        let before = db.execution_root_entries().latest_all().unwrap();
        let occ = db.workspace_occupancies().latest_all().unwrap();
        let events = db.audit_events().recent(None, 20).unwrap();
        let error = self
            .host
            .resolve_agent_deletion(&self.job.agent_id, decision, "fixture-operator")
            .await
            .unwrap_err();
        assert!(
            format!("{error:?}").contains(expected),
            "expected {expected:?}, got {error:?}"
        );
        assert_eq!(
            self.job,
            db.agent_deletions()
                .latest_for_agent(&self.job.agent_id)
                .unwrap()
                .unwrap()
        );
        assert_eq!(before, db.execution_root_entries().latest_all().unwrap());
        assert_eq!(occ, db.workspace_occupancies().latest_all().unwrap());
        assert_eq!(
            serde_json::to_value(events).unwrap(),
            serde_json::to_value(db.audit_events().recent(None, 20).unwrap()).unwrap()
        );
    }
}

#[tokio::test]
async fn workspace_resume_retains_registration_once_across_restart() {
    let mut stop = Stop::new().await;
    stop.reject(
        AgentDeletionResolution::QuarantineWorktree {
            execution_root_id: stop.root.execution_root_id.clone(),
        },
        "no durable relation",
    )
    .await;
    let repo = stop.git.path().join("repo");
    let other = retained_cleanup_fixture(&stop.host, "unrelated");
    let other_path = stop.git.path().join("other");
    git(
        &repo,
        &[
            "worktree",
            "add",
            "-b",
            "other",
            other_path.to_str().unwrap(),
        ],
    );
    let unrelated = register_deletion_worktree_fixture(&stop.host, &other, &repo, &other_path);
    stop.host
        .runtime_db()
        .execution_root_entries()
        .upsert(&unrelated)
        .unwrap();
    let before = git(&repo, &["show-ref"]);
    let (a, b) = tokio::join!(stop.resume(), stop.resume());
    assert_eq!(a, b);
    assert_eq!(a.status, AgentDeletionStatus::Pending);
    let config = (*stop.host.config()).clone();
    drop(stop.host);
    stop.host =
        RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("done"))).unwrap();
    assert_eq!(stop.resume().await, a);
    stop.host.execute_deletion_job(a.clone()).await.unwrap();
    let completed = stop.resume().await;
    assert_eq!(completed.deletion_id, stop.job.deletion_id);
    assert_eq!(completed.status, AgentDeletionStatus::Completed);
    assert!(completed.workspace_resume.unwrap().consumed_at.is_some());
    let db = stop.host.runtime_db();
    for root in [&stop.root, &unrelated] {
        assert_eq!(
            db.execution_root_entries()
                .get(&root.execution_root_id)
                .unwrap()
                .as_ref(),
            Some(root)
        );
    }
    assert_eq!(
        stop.host.agent_identity_record(&other.agent_id).unwrap(),
        Some(other)
    );
    assert!(!stop.root.filesystem_path.exists());
    assert!(other_path.join(".git").exists());
    assert_eq!(before, git(&repo, &["show-ref"]));
    let events = serde_json::to_string(&db.audit_events().recent(None, 100).unwrap()).unwrap();
    assert_eq!(
        events.matches("agent_deletion_workspace_resumed").count(),
        1
    );
    assert!(events.contains("fixture-operator") && events.contains("occ-before-registration"));
}

#[tokio::test]
async fn workspace_resume_rechecks_before_consumption() {
    let stop = Stop::new().await;
    let pending = stop.resume().await;
    let path = &stop.root.filesystem_path;
    std::fs::create_dir(path).unwrap();
    std::fs::write(path.join("new"), "keep").unwrap();
    stop.host.execute_deletion_job(pending).await.unwrap_err();
    let parked = stop.resume().await;
    assert_eq!(parked.status, AgentDeletionStatus::NeedsAttention);
    assert_eq!(parked.phase, AgentDeletionPhase::Workspace);
    assert!(parked.workspace_resume.unwrap().invalidated_at.is_some());
    assert_eq!(std::fs::read(path.join("new")).unwrap(), b"keep");
    assert_eq!(
        stop.host
            .runtime_db()
            .execution_root_entries()
            .get(&stop.root.execution_root_id)
            .unwrap(),
        Some(stop.root)
    );
}

#[tokio::test]
async fn workspace_resume_shares_released_at_validation_for_legacy_and_mismatched_values() {
    let stop = Stop::new().await;
    let db = stop.host.runtime_db();
    let payload_released = stop.occupancy.released_at.expect("released occupancy");
    let same_ms_diff_ns = if payload_released.timestamp_subsec_nanos() % 1_000_000 == 999_999 {
        payload_released - chrono::Duration::nanoseconds(1)
    } else {
        payload_released + chrono::Duration::nanoseconds(1)
    };

    // 1) Same-ms different-ns legacy column, malformed timestamp, and single-sided NULL must reject!
    for (bad_col, expected_err) in [
        (
            Some(same_ms_diff_ns.to_rfc3339()),
            "inconsistent occupancy record",
        ),
        (
            Some("not-a-timestamp".into()),
            "inconsistent occupancy record",
        ),
        (None, "live projection, task or occupancy"),
    ] {
        db.transaction(|tx| {
            tx.execute(
                "UPDATE workspace_occupancies SET released_at = ?1 WHERE occupancy_id = ?2",
                rusqlite::params![bad_col, stop.occupancy.occupancy_id],
            )?;
            Ok(())
        })
        .unwrap();
        stop.reject(stop.decision(), expected_err).await;
    }

    // Also test opposite single-sided NULL (payload.released_at = None, column = Some).
    let mut null_payload_occ = stop.occupancy.clone();
    null_payload_occ.released_at = None;
    let null_payload_json = serde_json::to_string(&null_payload_occ).unwrap();
    db.transaction(|tx| {
        tx.execute(
            "UPDATE workspace_occupancies SET released_at = ?1, payload_json = ?2 WHERE occupancy_id = ?3",
            rusqlite::params![
                crate::runtime_db::repositories::timestamp(payload_released),
                null_payload_json,
                stop.occupancy.occupancy_id
            ],
        )?;
        Ok(())
    })
    .unwrap();
    stop.reject(stop.decision(), "active occupancy").await;
    // Restore payload_json before testing legacy full-precision UTC acceptance.
    db.workspace_occupancies().upsert(&stop.occupancy).unwrap();

    // 2) Legacy writer exact full-precision UTC (`to_rfc3339()`) for the exact same instant must succeed!
    let legacy_col = payload_released.to_rfc3339();
    assert!(legacy_col.ends_with("+00:00"));
    db.transaction(|tx| {
        tx.execute(
            "UPDATE workspace_occupancies SET released_at = ?1 WHERE occupancy_id = ?2",
            rusqlite::params![legacy_col, stop.occupancy.occupancy_id],
        )?;
        Ok(())
    })
    .unwrap();
    let pending = stop.resume().await;
    assert_eq!(pending.status, AgentDeletionStatus::Pending);
    stop.host.execute_deletion_job(pending).await.unwrap();
    let completed = stop.resume().await;
    assert_eq!(completed.status, AgentDeletionStatus::Completed);
}
