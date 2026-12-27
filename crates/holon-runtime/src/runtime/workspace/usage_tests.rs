use super::*;
use crate::{
    config::AppConfig,
    host_registry::RuntimeRegistry,
    runtime::acp_model::state_execution_root_and_access,
    runtime_db::RuntimeDb,
    system::{
        WorkspaceAccessMode, WorkspaceEffectiveAccess, WorkspaceProjectionKind,
        WorkspaceUsageIntent,
    },
    types::{
        agent_home_workspace_id, ActiveWorkspaceEntry, AgentIdentityRecord, AgentKind,
        AgentOwnership, AgentProfilePreset, AgentRegistryStatus, AgentState, AgentStatus,
        AgentVisibility, ExecutionRootEntry, TaskKind, TaskRecord, TaskStatus,
        WorkspaceOccupancyRecord, WorktreeArtifactMetadata, WorktreeGeneration, WorktreeProvenance,
    },
};
use chrono::Utc;
use rusqlite::params;
use serde_json::json;
use tempfile::tempdir;

struct UsageFixture {
    _home: tempfile::TempDir,
    db: RuntimeDb,
    registry: RuntimeRegistry,
    ws_a: String,
    ws_b: String,
    root_a1: ExecutionRootEntry,
    root_a2: ExecutionRootEntry,
    root_b1: ExecutionRootEntry,
}

impl UsageFixture {
    fn new() -> Self {
        let home = tempdir().unwrap();
        std::fs::write(
            home.path().join("config.json"),
            r#"{"model":{"default":"openai/gpt-5.4"}}"#,
        )
        .unwrap();
        let config = AppConfig::load_with_home(Some(home.path().to_path_buf())).unwrap();
        let db =
            RuntimeDb::open_and_migrate(config.runtime_db_path(), config.runtime_db_lock_path())
                .unwrap();
        let registry = RuntimeRegistry::new(config, db.clone()).unwrap();

        let ws_a = "ws_usage_a".to_string();
        let ws_b = "ws_usage_b".to_string();
        let anchor_a = home.path().join("repo-a");
        let anchor_b = home.path().join("repo-b");
        let wt_a1 = home.path().join("repo-a-wt-1");
        let wt_a2 = home.path().join("repo-a-wt-2");
        let wt_b1 = home.path().join("repo-b-wt-1");
        for dir in [&anchor_a, &anchor_b, &wt_a1, &wt_a2, &wt_b1] {
            std::fs::create_dir_all(dir).unwrap();
        }
        registry
            .host_storage()
            .append_workspace_entry(&WorkspaceEntry::new(
                ws_a.clone(),
                anchor_a.clone(),
                Some("repo-a".into()),
            ))
            .unwrap();
        registry
            .host_storage()
            .append_workspace_entry(&WorkspaceEntry::new(
                ws_b.clone(),
                anchor_b.clone(),
                Some("repo-b".into()),
            ))
            .unwrap();

        let now = Utc::now();
        let root_a1 = make_worktree_root(&ws_a, "root_a1", &wt_a1, "gen_a1", now);
        let root_a2 = make_worktree_root(&ws_a, "root_a2", &wt_a2, "gen_a2", now);
        let root_b1 = make_worktree_root(&ws_b, "root_b1", &wt_b1, "gen_b1", now);
        db.execution_root_entries().upsert(&root_a1).unwrap();
        db.execution_root_entries().upsert(&root_a2).unwrap();
        db.execution_root_entries().upsert(&root_b1).unwrap();

        Self {
            _home: home,
            db,
            registry,
            ws_a,
            ws_b,
            root_a1,
            root_a2,
            root_b1,
        }
    }

    fn upsert_identity(
        &self,
        agent_id: &str,
        incarnation: u64,
        visibility: AgentVisibility,
        status: AgentRegistryStatus,
    ) {
        let mut record = AgentIdentityRecord::new(
            agent_id.to_string(),
            AgentKind::Named,
            visibility,
            AgentOwnership::SelfOwned,
            AgentProfilePreset::PublicNamed,
            None,
            None,
        );
        record.incarnation = incarnation;
        record.status = status;
        self.registry.append_agent_identity(&record).unwrap();
    }

    fn upsert_state(&self, state: &AgentState) {
        self.db
            .transaction(|tx| crate::runtime_db::evidence::upsert_agent_state_tx(tx, state))
            .unwrap();
    }

    fn active_entry(
        &self,
        root: &ExecutionRootEntry,
        access_mode: WorkspaceAccessMode,
    ) -> ActiveWorkspaceEntry {
        ActiveWorkspaceEntry {
            workspace_id: root.workspace_id.clone(),
            workspace_anchor: root.filesystem_path.clone(),
            execution_root_id: root.execution_root_id.clone(),
            execution_root: root.filesystem_path.clone(),
            projection_kind: root.root_kind,
            access_mode,
            cwd: root.filesystem_path.clone(),
            occupancy_id: None,
            projection_metadata: None,
        }
    }

    fn upsert_task(
        &self,
        task_id: &str,
        owner_agent_id: &str,
        incarnation: Option<u64>,
        status: TaskStatus,
        kind: TaskKind,
        detail: serde_json::Value,
    ) {
        let now = Utc::now();
        let task = TaskRecord {
            id: task_id.to_string(),
            agent_id: owner_agent_id.to_string(),
            kind,
            status: status.clone(),
            created_at: now,
            updated_at: now,
            parent_message_id: None,
            work_item_id: None,
            summary: Some(format!("fixture task {task_id}")),
            detail: Some(detail),
            recovery: None,
        };
        self.db.tasks().upsert(&task).unwrap();
        let conn = self.db.connection().unwrap();
        if let Some(inc) = incarnation {
            conn.execute(
                "UPDATE tasks SET identity_incarnation = ?1, task_publication_revision = 1, task_birth_seq = 1 WHERE task_id = ?2",
                params![inc as i64, task_id],
            )
            .unwrap();
        } else {
            conn.execute(
                "UPDATE tasks SET identity_incarnation = NULL, task_publication_revision = NULL, task_birth_seq = NULL WHERE task_id = ?1",
                params![task_id],
            )
            .unwrap();
        }
    }

    fn insert_occupancy(
        &self,
        occupancy_id: &str,
        root: &ExecutionRootEntry,
        holder_agent_id: &str,
        access_mode: WorkspaceAccessMode,
        released: bool,
    ) {
        let now = Utc::now();
        let record = WorkspaceOccupancyRecord {
            occupancy_id: occupancy_id.to_string(),
            execution_root_id: root.execution_root_id.clone(),
            workspace_id: root.workspace_id.clone(),
            holder_agent_id: holder_agent_id.to_string(),
            access_mode,
            acquired_at: now,
            released_at: released.then_some(now),
        };
        self.db.workspace_occupancies().upsert(&record).unwrap();
    }

    fn clear_occupancies(&self) {
        self.db
            .connection()
            .unwrap()
            .execute("DELETE FROM workspace_occupancies", [])
            .unwrap();
    }
}

fn make_worktree_root(
    workspace_id: &str,
    execution_root_id: &str,
    path: &Path,
    generation_token: &str,
    now: chrono::DateTime<Utc>,
) -> ExecutionRootEntry {
    ExecutionRootEntry {
        execution_root_id: execution_root_id.to_string(),
        workspace_id: workspace_id.to_string(),
        filesystem_path: path.to_path_buf(),
        root_kind: WorkspaceProjectionKind::GitWorktreeRoot,
        worktree: Some(WorktreeArtifactMetadata {
            provenance: WorktreeProvenance::RuntimeCreated,
            registered_by_agent_id: None,
            registered_by_incarnation: None,
            authorized_agent_ids: Vec::new(),
            branch: Some(format!("branch-{execution_root_id}")),
            branch_ref: Some(format!("refs/heads/branch-{execution_root_id}")),
            head_commit: Some("deadbeef".into()),
            detached: false,
            requested_base_ref: None,
            resolved_base_commit: None,
            git_common_dir: None,
            git_dir: None,
            generation: Some(WorktreeGeneration {
                token: generation_token.to_string(),
                checkout_birth: now,
                repository_birth: now,
            }),
            removal_intent: None,
            last_cleanup: None,
            availability: None,
        }),
        created_at: now,
        removed_at: None,
    }
}

#[tokio::test]
async fn workspace_state_projects_production_scale_usage_once_per_workspace() {
    use crate::types::{
        WorkspaceRootUsageView, WorkspaceUsageCompletenessKind, WorkspaceUsageHolderView,
        WorkspaceUsageReasonView, WorktreeSession,
    };
    use std::{cell::Cell, sync::Arc, time::Instant};

    let fx = UsageFixture::new();
    let mut config = (*fx.registry.config()).clone();
    config.default_agent_explicitly_configured = false;
    let host = crate::host::RuntimeHost::new_with_provider(
        config,
        Arc::new(crate::provider::StubProvider::new("unused")),
    )
    .unwrap();
    let runtime = host.default_runtime().await.unwrap();
    let repo = fx._home.path().join("scale");
    std::fs::create_dir(&repo).unwrap();
    let ws = host.ensure_workspace_entry(repo.clone()).unwrap();
    runtime.attach_workspace(&ws).await.unwrap();
    let mut roots = Vec::new();
    for i in 0..607 {
        let path = fx._home.path().join(format!("checkout-{i}"));
        std::fs::create_dir(&path).unwrap();
        let entry = make_worktree_root(
            &ws.workspace_id,
            &format!("scale_{i:03}"),
            &path,
            &format!("gen_{i}"),
            Utc::now(),
        );
        fx.db.execution_root_entries().upsert(&entry).unwrap();
        roots.push(entry);
    }
    for i in 0..574 {
        fx.upsert_identity(
            &format!("holder_{i}"),
            1,
            AgentVisibility::Public,
            AgentRegistryStatus::Active,
        );
    }
    fx.db
        .transaction(|tx| {
            for i in 0..1514 {
                let mut state = AgentState::new(format!("holder_{i}"));
                state.attached_workspaces = vec![ws.workspace_id.clone()];
                if i < 574 {
                    state.active_workspace_entry =
                        Some(fx.active_entry(&roots[i], WorkspaceAccessMode::ExclusiveWrite));
                }
                if i < 100 {
                    state.worktree_session = Some(WorktreeSession {
                        original_cwd: repo.clone(),
                        original_branch: "main".into(),
                        worktree_path: roots[i].filesystem_path.clone(),
                        worktree_branch: format!("branch-{i}"),
                    });
                }
                crate::runtime_db::evidence::upsert_agent_state_tx(tx, &state)?;
            }
            Ok(())
        })
        .unwrap();

    let start = Instant::now();
    let result = runtime.workspace_state_result().await.unwrap();
    let elapsed = start.elapsed();
    eprintln!(
        "workspace_state_result(607 roots, 1514 attached, 574 active, 100 legacy): {elapsed:?}"
    );
    // Independent wire baseline: one write holder per occupied checkout, with
    // the legacy reason coalesced, and an explicit empty view for the rest.
    let views = result
        .usage
        .iter()
        .filter(|v| {
            v.execution_root_id
                .as_deref()
                .is_some_and(|id| id.starts_with("scale_"))
        })
        .collect::<Vec<_>>();
    assert_eq!(views.len(), roots.len());
    for (i, (view, root)) in views.iter().zip(&roots).enumerate() {
        let mut reasons = vec![WorkspaceUsageReasonView::ActiveSelection {
            execution_root_id: root.execution_root_id.clone(),
            projection_kind: root.root_kind,
            intent: WorkspaceUsageIntent::Write,
            exclusive: false,
        }];
        if i < 100 {
            reasons.push(WorkspaceUsageReasonView::LegacyWorktreeSession {
                worktree_path: Some(root.filesystem_path.clone()),
            });
        }
        let holder = WorkspaceUsageHolderView {
            agent_id: format!("holder_{i}"),
            incarnation: Some(1),
            workspace_id: ws.workspace_id.clone(),
            execution_root_id: Some(root.execution_root_id.clone()),
            execution_root_path: Some(root.filesystem_path.clone()),
            root_generation: Some(format!("gen_{i}")),
            intent: WorkspaceUsageIntent::Write,
            exclusive: false,
            reasons,
        };
        assert_eq!(
            **view,
            WorkspaceRootUsageView {
                workspace_id: ws.workspace_id.clone(),
                execution_root_id: Some(root.execution_root_id.clone()),
                completeness: WorkspaceUsageCompletenessKind::Complete,
                exclusive: false,
                holders: if i < 574 { vec![holder] } else { vec![] },
                redacted_holder_count: 0,
                has_redacted_write_intent: false,
                uncertainty_count: 0,
                uncertainty_kinds: vec![],
                concurrent_write_warning: None,
            }
        );
    }
    assert!(
        elapsed.as_millis() < 500,
        "workspace state took {elapsed:?}"
    );

    thread_local! { static QUERIES: Cell<usize> = const { Cell::new(0) }; }
    let queries = roots
        .iter()
        .map(|root| {
            WorkspaceUsageQuery::for_workspace(&ws.workspace_id)
                .with_execution_root(&root.execution_root_id)
        })
        .collect::<Vec<_>>();
    let mut conn = fx.db.connection().unwrap();
    QUERIES.set(0);
    conn.trace(Some(|_| QUERIES.set(QUERIES.get() + 1)));
    usage::query_workspace_display_usage_batch_on(&conn, &queries, &[]).unwrap();
    eprintln!("display batch statements: {}", QUERIES.get());
    assert!(QUERIES.get() <= 10);
    host.shutdown().await.unwrap();
}

#[cfg(unix)]
#[test]
fn workspace_usage_aliases_cover_ancestors_but_legacy_only_keeps_deepest_ties() {
    let fx = UsageFixture::new();
    let nested = fx.root_a1.filesystem_path.join("nested");
    std::fs::create_dir(&nested).unwrap();
    let alias = fx._home.path().join("alias");
    std::os::unix::fs::symlink(&nested, &alias).unwrap();
    for id in ["nested_a", "nested_b"] {
        let entry = make_worktree_root(&fx.ws_a, id, &nested, id, Utc::now());
        fx.db.execution_root_entries().upsert(&entry).unwrap();
    }

    fx.upsert_identity(
        "alice",
        1,
        AgentVisibility::Public,
        AgentRegistryStatus::Active,
    );
    let mut state = AgentState::new("alice");
    let mut active = fx.active_entry(&fx.root_b1, WorkspaceAccessMode::SharedRead);
    active.cwd = alias.join("missing");
    state.worktree_session = Some(crate::types::WorktreeSession {
        original_cwd: active.execution_root.clone(),
        original_branch: "main".into(),
        worktree_path: active.cwd.clone(),
        worktree_branch: "nested".into(),
    });
    state.active_workspace_entry = Some(active);
    fx.upsert_state(&state);

    let queries = ["nested_b", "root_a1", "root_a2", "nested_a"]
        .map(|id| WorkspaceUsageQuery::for_workspace(&fx.ws_a).with_execution_root(id));
    let views = usage::query_workspace_display_usage_batch(&fx.db, &queries, &[]).unwrap();
    for (view, legacy_root) in views
        .iter()
        .zip([Some("nested_b"), None, None, Some("nested_a")])
    {
        let mut ids = view
            .holders
            .iter()
            .map(|holder| holder.execution_root_id.as_deref().unwrap())
            .collect::<Vec<_>>();
        ids.sort_unstable();
        if view.query.execution_root_id.as_deref() == Some("root_a2") {
            assert!(ids.is_empty());
        } else if let Some(id) = legacy_root {
            assert_eq!(ids, [id, "root_b1"]);
        } else {
            assert_eq!(ids, ["root_b1"]);
        }
    }
}

#[test]
fn workspace_usage_coalesces_same_holder_sources_and_isolates_incarnations_and_roots() {
    let fx = UsageFixture::new();
    fx.upsert_identity(
        "alice",
        2,
        AgentVisibility::Public,
        AgentRegistryStatus::Active,
    );
    fx.upsert_identity(
        "charlie",
        1,
        AgentVisibility::Public,
        AgentRegistryStatus::Active,
    );

    // alice (incarnation 2) has active selection on root_a1 (SharedRead).
    let mut alice_state = AgentState::new("alice");
    alice_state.attached_workspaces = vec![agent_home_workspace_id("alice"), fx.ws_a.clone()];
    alice_state.active_workspace_entry =
        Some(fx.active_entry(&fx.root_a1, WorkspaceAccessMode::SharedRead));
    fx.upsert_state(&alice_state);

    // charlie is active on a completely separate workspace ws_b / root_b1.
    let mut charlie_state = AgentState::new("charlie");
    charlie_state.attached_workspaces = vec![agent_home_workspace_id("charlie"), fx.ws_b.clone()];
    charlie_state.active_workspace_entry =
        Some(fx.active_entry(&fx.root_b1, WorkspaceAccessMode::ExclusiveWrite));
    fx.upsert_state(&charlie_state);

    // alice (incarnation 2) owns a running task on root_a1 (gen_a1).
    fx.upsert_task(
        "task_alice_inc2_root1",
        "alice",
        Some(2),
        TaskStatus::Running,
        TaskKind::CommandTask,
        json!({
            "workspace_id": fx.ws_a,
            "execution_root_id": fx.root_a1.execution_root_id,
            "root_generation": "gen_a1",
        }),
    );

    // Same agent_id "alice", DIFFERENT incarnation (incarnation 1), owns a running task on root_a1.
    fx.upsert_task(
        "task_alice_inc1_root1",
        "alice",
        Some(1),
        TaskStatus::Running,
        TaskKind::WorktreeSubagentTask,
        json!({
            "worktree": {
                "worktree_path": fx.root_a1.filesystem_path,
                "registration": {
                    "workspace_id": fx.ws_a,
                    "execution_root_id": fx.root_a1.execution_root_id,
                    "generation_token": "gen_a1",
                    "parent_incarnation": 1,
                }
            }
        }),
    );

    // alice (incarnation 2) also owns a running task on a DIFFERENT root (root_a2, gen_a2).
    fx.upsert_task(
        "task_alice_inc2_root2",
        "alice",
        Some(2),
        TaskStatus::Running,
        TaskKind::CommandTask,
        json!({
            "workspace_id": fx.ws_a,
            "execution_root_id": fx.root_a2.execution_root_id,
            "root_generation": "gen_a2",
        }),
    );

    // Live running execution for alice (incarnation 2) on root_a1 (gen_a1).
    let live = vec![WorkspaceExecutionObservation {
        execution_id: "exec_alice_1".into(),
        holder_agent_id: "alice".into(),
        holder_incarnation: Some(2),
        workspace_id: Some(fx.ws_a.clone()),
        execution_root_id: Some(fx.root_a1.execution_root_id.clone()),
        root_generation: Some("gen_a1".into()),
        execution_root_path: Some(fx.root_a1.filesystem_path.clone()),
        intent: Some(WorkspaceUsageIntent::Write),
        state: WorkspaceExecutionState::Running,
    }];

    // Query scoped to ws_a + root_a1 + gen_a1.
    let view_a1 = fx
        .registry
        .workspace_usage_view(
            &WorkspaceUsageQuery::for_workspace(&fx.ws_a)
                .with_execution_root(&fx.root_a1.execution_root_id)
                .with_root_generation("gen_a1"),
            &live,
        )
        .unwrap();

    assert_eq!(view_a1.completeness, WorkspaceUsageCompleteness::Complete);
    assert_eq!(
        view_a1.holders.len(),
        2,
        "alice(inc=1) and alice(inc=2) must stay separate; root_a2 and ws_b must not leak in"
    );

    let inc1 = view_a1
        .holders
        .iter()
        .find(|h| h.holder.agent_id == "alice" && h.holder.incarnation == Some(1))
        .expect("alice incarnation 1 entry");
    assert_eq!(inc1.reasons.len(), 1);
    assert!(matches!(
        &inc1.reasons[0],
        WorkspaceUsageReason::NonterminalTask { task_id, .. } if task_id == "task_alice_inc1_root1"
    ));

    let inc2 = view_a1
        .holders
        .iter()
        .find(|h| h.holder.agent_id == "alice" && h.holder.incarnation == Some(2))
        .expect("alice incarnation 2 entry");
    assert_eq!(inc2.intent, WorkspaceUsageIntent::Write);
    assert_eq!(
        inc2.reasons.len(),
        3,
        "same holder/incarnation must coalesce all 3 sources without dropping any reason"
    );
    assert!(inc2
        .reasons
        .iter()
        .any(|r| matches!(r, WorkspaceUsageReason::ActiveSelection { .. })));
    assert!(inc2.reasons.iter().any(|r| matches!(
        r,
        WorkspaceUsageReason::NonterminalTask { task_id, .. } if task_id == "task_alice_inc2_root1"
    )));
    assert!(inc2.reasons.iter().any(|r| matches!(
        r,
        WorkspaceUsageReason::InFlightExecution { execution_id, .. } if execution_id == "exec_alice_1"
    )));

    // Holder-incarnation-scoped query isolates incarnation 1 vs incarnation 2.
    let only_inc1 = fx
        .registry
        .workspace_usage_view(
            &WorkspaceUsageQuery::for_workspace(&fx.ws_a)
                .with_execution_root(&fx.root_a1.execution_root_id)
                .with_holder("alice", Some(1)),
            &live,
        )
        .unwrap();
    assert_eq!(only_inc1.holders.len(), 1);
    assert_eq!(only_inc1.holders[0].holder.incarnation, Some(1));

    // Mismatched root generation query returns empty and complete.
    let wrong_gen = fx
        .registry
        .workspace_usage_view(
            &WorkspaceUsageQuery::for_workspace(&fx.ws_a)
                .with_execution_root(&fx.root_a1.execution_root_id)
                .with_root_generation("gen_other"),
            &live,
        )
        .unwrap();
    assert!(wrong_gen.is_proven_unused());

    // Workspace-wide query keeps root_a1 and root_a2 distinct and excludes ws_b.
    let ws_a_all = fx
        .registry
        .workspace_usage_view(&WorkspaceUsageQuery::for_workspace(&fx.ws_a), &live)
        .unwrap();
    assert_eq!(ws_a_all.holders.len(), 3);
    assert!(ws_a_all
        .holders
        .iter()
        .all(|h| h.workspace_id == fx.ws_a && h.holder.agent_id != "charlie"));
}

#[test]
fn workspace_usage_excludes_passive_attachments_and_legacy_occupancies_and_protects_across_switch_stop_cancel(
) {
    let fx = UsageFixture::new();
    fx.upsert_identity(
        "alice",
        1,
        AgentVisibility::Public,
        AgentRegistryStatus::Active,
    );
    fx.upsert_identity(
        "bob",
        1,
        AgentVisibility::Public,
        AgentRegistryStatus::Active,
    );

    // Phase 0: bob is passively attached to ws_a AND has both active + released legacy occupancies.
    let mut bob_state = AgentState::new("bob");
    bob_state.attached_workspaces = vec![agent_home_workspace_id("bob"), fx.ws_a.clone()];
    bob_state.active_workspace_entry = None;
    fx.upsert_state(&bob_state);
    fx.insert_occupancy(
        "occ_bob_active",
        &fx.root_a1,
        "bob",
        WorkspaceAccessMode::ExclusiveWrite,
        false,
    );
    fx.insert_occupancy(
        "occ_bob_released",
        &fx.root_a1,
        "bob",
        WorkspaceAccessMode::SharedRead,
        true,
    );

    let q_a1 = WorkspaceUsageQuery::for_workspace(&fx.ws_a)
        .with_execution_root(&fx.root_a1.execution_root_id)
        .with_root_generation("gen_a1");
    let phase0 = fx.registry.workspace_usage_view(&q_a1, &[]).unwrap();
    assert!(
        phase0.is_proven_unused(),
        "passive attachment and historical/legacy occupancies must not count as usage"
    );

    // Phase 1: alice holds active selection + running task + running execution on root_a1.
    let mut alice_state = AgentState::new("alice");
    alice_state.attached_workspaces = vec![agent_home_workspace_id("alice"), fx.ws_a.clone()];
    alice_state.active_workspace_entry =
        Some(fx.active_entry(&fx.root_a1, WorkspaceAccessMode::ExclusiveWrite));
    fx.upsert_state(&alice_state);
    fx.upsert_task(
        "task_lifecycle",
        "alice",
        Some(1),
        TaskStatus::Running,
        TaskKind::CommandTask,
        json!({
            "workspace_id": fx.ws_a,
            "execution_root_id": fx.root_a1.execution_root_id,
            "root_generation": "gen_a1",
        }),
    );
    let mut exec = WorkspaceExecutionObservation {
        execution_id: "exec_lifecycle".into(),
        holder_agent_id: "alice".into(),
        holder_incarnation: Some(1),
        workspace_id: Some(fx.ws_a.clone()),
        execution_root_id: Some(fx.root_a1.execution_root_id.clone()),
        root_generation: Some("gen_a1".into()),
        execution_root_path: Some(fx.root_a1.filesystem_path.clone()),
        intent: Some(WorkspaceUsageIntent::Write),
        state: WorkspaceExecutionState::Running,
    };

    let phase1 = fx
        .registry
        .workspace_usage_view(&q_a1, std::slice::from_ref(&exec))
        .unwrap();
    assert_eq!(phase1.holders.len(), 1);
    assert_eq!(phase1.holders[0].reasons.len(), 3);

    // Phase 2: alice switches active selection to root_a2 while task and execution remain running on root_a1.
    alice_state.active_workspace_entry =
        Some(fx.active_entry(&fx.root_a2, WorkspaceAccessMode::SharedRead));
    fx.upsert_state(&alice_state);

    let phase2_a1 = fx
        .registry
        .workspace_usage_view(&q_a1, std::slice::from_ref(&exec))
        .unwrap();
    assert_eq!(phase2_a1.holders.len(), 1);
    assert_eq!(
        phase2_a1.holders[0].reasons.len(),
        2,
        "switching roots must keep protecting original root via task + execution"
    );
    let phase2_a2 = fx
        .registry
        .workspace_usage_view(
            &WorkspaceUsageQuery::for_workspace(&fx.ws_a)
                .with_execution_root(&fx.root_a2.execution_root_id),
            std::slice::from_ref(&exec),
        )
        .unwrap();
    assert_eq!(phase2_a2.holders.len(), 1);
    assert_eq!(phase2_a2.holders[0].reasons.len(), 1);

    // Phase 3: alice stops (status=Stopped, active_workspace_entry=None), task and execution enter Cancelling.
    alice_state.status = AgentStatus::Stopped;
    alice_state.active_workspace_entry = None;
    fx.upsert_state(&alice_state);
    fx.upsert_task(
        "task_lifecycle",
        "alice",
        Some(1),
        TaskStatus::Cancelling,
        TaskKind::CommandTask,
        json!({
            "workspace_id": fx.ws_a,
            "execution_root_id": fx.root_a1.execution_root_id,
            "root_generation": "gen_a1",
        }),
    );
    exec.state = WorkspaceExecutionState::Cancelling;

    let phase3 = fx
        .registry
        .workspace_usage_view(&q_a1, std::slice::from_ref(&exec))
        .unwrap();
    assert_eq!(phase3.holders.len(), 1);
    assert_eq!(
        phase3.holders[0].reasons.len(),
        2,
        "stopping and cancelling must continue protecting root_a1"
    );

    // Phase 4: task finishes (Cancelled), execution is still Cancelling.
    fx.upsert_task(
        "task_lifecycle",
        "alice",
        Some(1),
        TaskStatus::Cancelled,
        TaskKind::CommandTask,
        json!({
            "workspace_id": fx.ws_a,
            "execution_root_id": fx.root_a1.execution_root_id,
            "root_generation": "gen_a1",
        }),
    );
    let phase4 = fx
        .registry
        .workspace_usage_view(&q_a1, std::slice::from_ref(&exec))
        .unwrap();
    assert_eq!(phase4.holders.len(), 1);
    assert_eq!(phase4.holders[0].reasons.len(), 1);

    // Phase 5: final execution exits -> root_a1 disappears and is proven unused.
    exec.state = WorkspaceExecutionState::Exited;
    let phase5 = fx
        .registry
        .workspace_usage_view(&q_a1, std::slice::from_ref(&exec))
        .unwrap();
    assert!(
        phase5.is_proven_unused(),
        "root must become unused only after the last reference ends"
    );
}

#[test]
fn workspace_usage_and_effective_access_are_invariant_to_missing_duplicate_and_stale_occupancies() {
    let fx = UsageFixture::new();
    fx.upsert_identity(
        "alice",
        1,
        AgentVisibility::Public,
        AgentRegistryStatus::Active,
    );
    fx.upsert_identity(
        "bob",
        1,
        AgentVisibility::Public,
        AgentRegistryStatus::Active,
    );
    fx.upsert_identity(
        "unattached",
        1,
        AgentVisibility::Public,
        AgentRegistryStatus::Active,
    );

    let mut alice_state = AgentState::new("alice");
    alice_state.attached_workspaces = vec![agent_home_workspace_id("alice"), fx.ws_a.clone()];
    alice_state.active_workspace_entry =
        Some(fx.active_entry(&fx.root_a1, WorkspaceAccessMode::SharedRead));
    fx.upsert_state(&alice_state);

    let mut bob_state = AgentState::new("bob");
    bob_state.attached_workspaces = vec![agent_home_workspace_id("bob"), fx.ws_a.clone()];
    bob_state.active_workspace_entry =
        Some(fx.active_entry(&fx.root_a2, WorkspaceAccessMode::ExclusiveWrite));
    fx.upsert_state(&bob_state);

    let mut unattached_state = AgentState::new("unattached");
    unattached_state.attached_workspaces = vec![agent_home_workspace_id("unattached")];
    unattached_state.active_workspace_entry =
        Some(fx.active_entry(&fx.root_a1, WorkspaceAccessMode::ExclusiveWrite));
    fx.upsert_state(&unattached_state);

    let query = WorkspaceUsageQuery::for_workspace(&fx.ws_a);
    let check_access = || {
        (
            resolve_effective_workspace_access(&alice_state, Some(WorkspaceUsageIntent::Write)),
            resolve_effective_workspace_access(&bob_state, Some(WorkspaceUsageIntent::Write)),
            resolve_effective_workspace_access(&bob_state, Some(WorkspaceUsageIntent::Read)),
            resolve_effective_workspace_access(
                &unattached_state,
                Some(WorkspaceUsageIntent::Write),
            ),
        )
    };

    // Baseline (missing occupancies).
    fx.clear_occupancies();
    let baseline_view = fx.registry.workspace_usage_view(&query, &[]).unwrap();
    let baseline_access = check_access();
    assert_eq!(
        baseline_access,
        (
            WorkspaceEffectiveAccess::ReadOnly,
            WorkspaceEffectiveAccess::ReadWrite,
            WorkspaceEffectiveAccess::ReadOnly,
            WorkspaceEffectiveAccess::Unauthorized,
        )
    );

    // Perturbation 1: duplicate active occupancy rows for the same holders.
    fx.insert_occupancy(
        "occ_dup_1",
        &fx.root_a1,
        "alice",
        WorkspaceAccessMode::ExclusiveWrite,
        false,
    );
    fx.insert_occupancy(
        "occ_dup_2",
        &fx.root_a1,
        "alice",
        WorkspaceAccessMode::ExclusiveWrite,
        false,
    );
    fx.insert_occupancy(
        "occ_dup_bob",
        &fx.root_a2,
        "bob",
        WorkspaceAccessMode::SharedRead,
        false,
    );
    assert_eq!(
        fx.registry.workspace_usage_view(&query, &[]).unwrap(),
        baseline_view,
        "duplicate occupancy rows must not change derived usage view"
    );
    assert_eq!(check_access(), baseline_access);

    // Perturbation 2: stale ExclusiveWrite occupancy for unattached & ghost holders + released history.
    fx.insert_occupancy(
        "occ_stale_unattached",
        &fx.root_a1,
        "unattached",
        WorkspaceAccessMode::ExclusiveWrite,
        false,
    );
    fx.insert_occupancy(
        "occ_stale_ghost",
        &fx.root_a1,
        "ghost-agent",
        WorkspaceAccessMode::ExclusiveWrite,
        false,
    );
    fx.insert_occupancy(
        "occ_released_hist",
        &fx.root_a2,
        "ghost-agent",
        WorkspaceAccessMode::ExclusiveWrite,
        true,
    );
    assert_eq!(
        fx.registry.workspace_usage_view(&query, &[]).unwrap(),
        baseline_view,
        "stale/historical occupancy rows must not change derived usage view"
    );
    assert_eq!(check_access(), baseline_access);

    // Perturbation 3: clear all occupancies again (missing).
    fx.clear_occupancies();
    assert_eq!(
        fx.registry.workspace_usage_view(&query, &[]).unwrap(),
        baseline_view,
        "missing occupancy rows must not change derived usage view"
    );
    assert_eq!(check_access(), baseline_access);
}

#[test]
fn workspace_usage_reports_incomplete_when_exit_association_incarnation_or_generation_unknown() {
    let fx = UsageFixture::new();
    fx.upsert_identity(
        "alice",
        1,
        AgentVisibility::Public,
        AgentRegistryStatus::Active,
    );
    fx.upsert_identity(
        "reborn",
        2,
        AgentVisibility::Public,
        AgentRegistryStatus::Active,
    );

    let q_a1 = WorkspaceUsageQuery::for_workspace(&fx.ws_a)
        .with_execution_root(&fx.root_a1.execution_root_id);

    // Case A: live execution with ExitUnknown protects root and reports Incomplete.
    let exit_unknown = vec![WorkspaceExecutionObservation {
        execution_id: "exec_unknown_exit".into(),
        holder_agent_id: "alice".into(),
        holder_incarnation: Some(1),
        workspace_id: Some(fx.ws_a.clone()),
        execution_root_id: Some(fx.root_a1.execution_root_id.clone()),
        root_generation: Some("gen_a1".into()),
        execution_root_path: Some(fx.root_a1.filesystem_path.clone()),
        intent: Some(WorkspaceUsageIntent::Write),
        state: WorkspaceExecutionState::ExitUnknown,
    }];
    let view_a = fx
        .registry
        .workspace_usage_view(&q_a1, &exit_unknown)
        .unwrap();
    assert_eq!(view_a.completeness, WorkspaceUsageCompleteness::Incomplete);
    assert!(!view_a.is_proven_unused());
    assert_eq!(view_a.holders.len(), 1);
    assert!(view_a.uncertainties.iter().any(|u| matches!(
        u,
        WorkspaceUsageUncertainty::ExecutionExitUnknown { execution_id, .. }
            if execution_id == "exec_unknown_exit"
    )));

    // Case B: live execution with unknown workspace/root association never collapses to empty.
    let assoc_unknown = vec![WorkspaceExecutionObservation {
        execution_id: "exec_unknown_assoc".into(),
        holder_agent_id: "alice".into(),
        holder_incarnation: Some(1),
        workspace_id: None,
        execution_root_id: None,
        root_generation: None,
        execution_root_path: None,
        intent: None,
        state: WorkspaceExecutionState::Running,
    }];
    let view_b = fx
        .registry
        .workspace_usage_view(&q_a1, &assoc_unknown)
        .unwrap();
    assert!(view_b.holders.is_empty());
    assert_eq!(view_b.completeness, WorkspaceUsageCompleteness::Incomplete);
    assert!(
        !view_b.is_proven_unused(),
        "unknown association must never collapse to proven unused"
    );
    assert!(view_b.uncertainties.iter().any(|u| matches!(
        u,
        WorkspaceUsageUncertainty::ExecutionAssociationUnknown { execution_id, .. }
            if execution_id == "exec_unknown_assoc"
    )));

    // Case C: durable open run after Stop cleared active_workspace_entry while attached to ws_a.
    let mut stopped_running = AgentState::new("alice");
    stopped_running.status = AgentStatus::Stopped;
    stopped_running.current_run_id = Some("run_still_open".into());
    stopped_running.attached_workspaces = vec![agent_home_workspace_id("alice"), fx.ws_a.clone()];
    stopped_running.active_workspace_entry = None;
    fx.upsert_state(&stopped_running);
    let view_c = fx.registry.workspace_usage_view(&q_a1, &[]).unwrap();
    assert_eq!(view_c.completeness, WorkspaceUsageCompleteness::Incomplete);
    assert!(!view_c.is_proven_unused());
    assert!(view_c.uncertainties.iter().any(|u| matches!(
        u,
        WorkspaceUsageUncertainty::ExecutionAssociationUnknown {
            execution_id,
            source: WorkspaceExecutionSource::DurableRun,
            ..
        } if execution_id == "run_still_open"
    )));
    // Clear open run so subsequent subcases isolate their own failure mode.
    stopped_running.current_run_id = None;
    fx.upsert_state(&stopped_running);

    // Case D: generation-scoped query with a path-only task (no generation_token).
    fx.upsert_task(
        "task_path_only",
        "alice",
        Some(1),
        TaskStatus::Running,
        TaskKind::CommandTask,
        json!({
            "workdir": fx.root_a1.filesystem_path,
        }),
    );
    let view_d = fx
        .registry
        .workspace_usage_view(&q_a1.clone().with_root_generation("gen_a1"), &[])
        .unwrap();
    assert_eq!(view_d.completeness, WorkspaceUsageCompleteness::Incomplete);
    assert_eq!(view_d.holders.len(), 1);
    assert!(view_d.uncertainties.iter().any(|u| matches!(
        u,
        WorkspaceUsageUncertainty::RootGenerationUnknown { record_id, .. }
            if record_id == "task_path_only"
    )));

    // Case E: recreated agent (incarnation=2) with legacy task lacking identity_incarnation.
    fx.upsert_task(
        "task_legacy_reborn",
        "reborn",
        None,
        TaskStatus::Running,
        TaskKind::CommandTask,
        json!({
            "workspace_id": fx.ws_a,
            "execution_root_id": fx.root_a2.execution_root_id,
            "root_generation": "gen_a2",
        }),
    );
    let view_e = fx
        .registry
        .workspace_usage_view(
            &WorkspaceUsageQuery::for_workspace(&fx.ws_a)
                .with_execution_root(&fx.root_a2.execution_root_id),
            &[],
        )
        .unwrap();
    assert_eq!(view_e.completeness, WorkspaceUsageCompleteness::Incomplete);
    assert_eq!(view_e.holders.len(), 1);
    assert_eq!(
        view_e.holders[0].holder.incarnation, None,
        "legacy task on reincarnated agent must not be guessed as incarnation 2"
    );
    assert!(view_e.uncertainties.iter().any(|u| matches!(
        u,
        WorkspaceUsageUncertainty::HolderIncarnationUnknown { holder_agent_id, .. }
            if holder_agent_id == "reborn"
    )));
}

#[test]
fn workspace_usage_display_projection_preserves_internal_safety_and_redacts_private_identities_and_paths(
) {
    let fx = UsageFixture::new();
    fx.upsert_identity(
        "public-agent",
        1,
        AgentVisibility::Public,
        AgentRegistryStatus::Active,
    );
    fx.upsert_identity(
        "private-child",
        1,
        AgentVisibility::Private,
        AgentRegistryStatus::Active,
    );

    let mut pub_state = AgentState::new("public-agent");
    pub_state.attached_workspaces = vec![agent_home_workspace_id("public-agent"), fx.ws_a.clone()];
    pub_state.active_workspace_entry =
        Some(fx.active_entry(&fx.root_a1, WorkspaceAccessMode::SharedRead));
    fx.upsert_state(&pub_state);

    let mut priv_state = AgentState::new("private-child");
    priv_state.attached_workspaces =
        vec![agent_home_workspace_id("private-child"), fx.ws_a.clone()];
    priv_state.active_workspace_entry =
        Some(fx.active_entry(&fx.root_a1, WorkspaceAccessMode::ExclusiveWrite));
    fx.upsert_state(&priv_state);

    let query = WorkspaceUsageQuery::for_workspace(&fx.ws_a)
        .with_execution_root(&fx.root_a1.execution_root_id);
    let internal = fx.registry.workspace_usage_view(&query, &[]).unwrap();

    // Internal safety check sees ALL holders, including Private child agents.
    assert_eq!(internal.holders.len(), 2);
    assert!(internal.is_in_use());
    assert!(internal.has_other_holders("public-agent", Some(1)));

    // Display view for `public-agent` (attached to ws_a) hides `private-child` identity/path.
    let agent_policy =
        WorkspaceUsageDisplayPolicy::for_agent("public-agent", vec![fx.ws_a.clone()]);
    let display_for_agent = internal.project_for_display(&agent_policy);
    assert_eq!(display_for_agent.holders.len(), 1);
    assert_eq!(display_for_agent.holders[0].holder.agent_id, "public-agent");
    assert_eq!(
        display_for_agent.holders[0].execution_root_path.as_deref(),
        Some(fx.root_a1.filesystem_path.as_path())
    );
    assert_eq!(display_for_agent.redacted_holder_count, 1);
    assert!(display_for_agent.has_redacted_write_intent);

    // Display view for an unauthorized external caller (not attached to ws_a) leaks neither identities nor paths.
    let unauthorized_policy =
        WorkspaceUsageDisplayPolicy::for_public_surface(Vec::<String>::new(), true);
    let display_unauthorized = internal.project_for_display(&unauthorized_policy);
    assert!(display_unauthorized.holders.is_empty());
    assert_eq!(display_unauthorized.redacted_holder_count, 2);
    assert!(display_unauthorized.has_redacted_write_intent);

    // Internal view remains completely unaffected by display projections.
    assert_eq!(internal.holders.len(), 2);
    assert!(internal
        .holders
        .iter()
        .any(|h| h.holder.agent_id == "private-child"));
}

#[test]
fn workspace_access_resolution_and_legacy_write_exclusivity_matrix() {
    let fx = UsageFixture::new();
    let detached_root = fx._home.path().join("detached");
    std::fs::create_dir_all(&detached_root).unwrap();

    // 1. Missing active selection never defaults to write.
    let detached_state = AgentState::new("alice");
    let detached_view = workspace_view_from_state(&detached_state, detached_root.clone()).unwrap();
    assert_eq!(detached_view.access_mode(), None);
    assert_eq!(
        detached_view.effective_access(),
        WorkspaceEffectiveAccess::Unauthorized
    );
    assert_eq!(
        state_execution_root_and_access(&detached_state, Some(detached_root.as_path())),
        (Some(detached_root.as_path()), None)
    );

    // 2. Foreign agent_home binding resolves to Unauthorized even if access_mode claims ExclusiveWrite.
    let mut foreign_home = AgentState::new("alice");
    foreign_home.attached_workspaces = vec![agent_home_workspace_id("alice")];
    foreign_home.active_workspace_entry = Some(ActiveWorkspaceEntry {
        workspace_id: agent_home_workspace_id("other-agent"),
        workspace_anchor: detached_root.clone(),
        execution_root_id: "canonical_root:agent_home:other-agent".into(),
        execution_root: detached_root.clone(),
        projection_kind: WorkspaceProjectionKind::CanonicalRoot,
        access_mode: WorkspaceAccessMode::ExclusiveWrite,
        cwd: detached_root.clone(),
        occupancy_id: None,
        projection_metadata: None,
    });
    assert_eq!(
        resolve_effective_workspace_access(&foreign_home, Some(WorkspaceUsageIntent::Write)),
        WorkspaceEffectiveAccess::Unauthorized
    );
    assert_eq!(
        workspace_view_from_state(&foreign_home, detached_root.clone())
            .unwrap()
            .access_mode(),
        None
    );

    // 3. Unattached project workspace resolves to Unauthorized.
    let mut unattached = AgentState::new("alice");
    unattached.attached_workspaces = vec![agent_home_workspace_id("alice")];
    unattached.active_workspace_entry =
        Some(fx.active_entry(&fx.root_a1, WorkspaceAccessMode::ExclusiveWrite));
    assert_eq!(
        resolve_effective_workspace_access(&unattached, Some(WorkspaceUsageIntent::Write)),
        WorkspaceEffectiveAccess::Unauthorized
    );

    // 4. Attached SharedRead stays ReadOnly even under Write intent.
    let mut read_only = AgentState::new("alice");
    read_only.attached_workspaces = vec![agent_home_workspace_id("alice"), fx.ws_a.clone()];
    read_only.active_workspace_entry =
        Some(fx.active_entry(&fx.root_a1, WorkspaceAccessMode::SharedRead));
    assert_eq!(
        resolve_effective_workspace_access(&read_only, Some(WorkspaceUsageIntent::Write)),
        WorkspaceEffectiveAccess::ReadOnly
    );

    // 5. Attached ExclusiveWrite preserves legitimate writes and narrows under Read intent.
    let mut writable = AgentState::new("alice");
    writable.attached_workspaces = vec![agent_home_workspace_id("alice"), fx.ws_a.clone()];
    writable.active_workspace_entry =
        Some(fx.active_entry(&fx.root_a1, WorkspaceAccessMode::ExclusiveWrite));
    assert_eq!(
        resolve_effective_workspace_access(&writable, None),
        WorkspaceEffectiveAccess::ReadWrite
    );
    assert_eq!(
        resolve_effective_workspace_access(&writable, Some(WorkspaceUsageIntent::Write)),
        WorkspaceEffectiveAccess::ReadWrite
    );
    assert_eq!(
        resolve_effective_workspace_access(&writable, Some(WorkspaceUsageIntent::Read)),
        WorkspaceEffectiveAccess::ReadOnly
    );

    // 6. #5844/#5845 cutover: write exclusivity and legacy occupancy acquisition
    // are removed; concurrent checkout admissions coexist without writing
    // legacy `workspace_occupancies` rows.
    let target =
        crate::host_registry::CheckoutFenceTarget::from_root_id(&fx.root_a1.execution_root_id);
    let _first = fx.registry.enter_checkout_admission(&target).unwrap();
    let _second = fx.registry.enter_checkout_admission(&target).unwrap();
    assert!(fx
        .registry
        .active_workspace_occupancies_for_root(&fx.root_a1.execution_root_id)
        .unwrap()
        .is_empty());
}

#[test]
fn workspace_usage_queries_use_active_partial_indexes_without_historical_table_scans() {
    let fx = UsageFixture::new();
    let conn = fx.db.connection().unwrap();

    for (label, sql, expected_index, table_name) in [
        (
            "active_or_invalid_agent_states",
            usage::ACTIVE_OR_INVALID_AGENT_STATES_SQL,
            "idx_agent_states_workspace_usage_candidates",
            "agent_states",
        ),
        (
            "pending_or_invalid_tool_executions",
            usage::PENDING_OR_INVALID_TOOL_EXECUTIONS_SQL,
            "idx_tool_executions_pending_candidates",
            "tool_executions",
        ),
        (
            "nonterminal_tasks",
            usage::NONTERMINAL_TASKS_SQL,
            "idx_tasks_nonterminal",
            "tasks",
        ),
        (
            "nonterminal_turns",
            usage::NONTERMINAL_TURNS_SQL,
            "idx_turn_records_nonterminal",
            "turn_records",
        ),
        (
            "open_execution_attempts",
            usage::OPEN_EXECUTION_ATTEMPTS_SQL,
            "execution_protocol_one_open_attempt",
            "execution_protocol_attempts",
        ),
    ] {
        let plan: Vec<String> = conn
            .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
            .unwrap()
            .query_map([], |row| row.get::<_, String>(3))
            .unwrap()
            .collect::<std::result::Result<Vec<_>, _>>()
            .unwrap();
        assert!(
            plan.iter()
                .any(|detail| detail.contains(&format!("USING INDEX {expected_index}"))),
            "{label} must use partial index {expected_index}, got plan: {plan:?}"
        );
        assert!(
            !plan
                .iter()
                .any(|detail| detail.trim() == format!("SCAN {table_name}")),
            "{label} must never fall back to an unindexed full-table SCAN {table_name}, got plan: {plan:?}"
        );
        assert!(
            !plan
                .iter()
                .any(|detail| detail.contains("USE TEMP B-TREE")),
            "{label} must satisfy ORDER BY directly from index without a temp B-tree sort, got plan: {plan:?}"
        );

        let mut stmt = conn.prepare(sql).unwrap();
        let mut rows = stmt.query([]).unwrap();
        while rows.next().unwrap().is_some() {}
        drop(rows);
        assert_eq!(
            stmt.get_status(rusqlite::StatementStatus::FullscanStep),
            0,
            "{label} must execute with 0 SQLite fullscan steps"
        );
    }
}

#[test]
fn query_workspace_usage_batch_and_agent_states_index_decouple_from_retired_subagents_and_preserve_multi_root_semantics(
) {
    let fx = UsageFixture::new();
    let now = Utc::now();
    let now_str = now.to_rfc3339();

    // Register 200 non-removed worktree roots in `fx.ws_a`.
    let mut scale_roots = Vec::with_capacity(200);
    for idx in 0..200usize {
        let root_id = format!("wt_scale_{idx:03}");
        let path = fx._home.path().join(format!("repo-a-scale-wt-{idx:03}"));
        let entry = make_worktree_root(
            &fx.ws_a,
            &root_id,
            &path,
            &format!("gen_scale_{idx:03}"),
            now,
        );
        fx.db.execution_root_entries().upsert(&entry).unwrap();
        scale_roots.push(entry);
    }

    // Bulk-seed 5,000 retired/stopped subagents in `agent_states` and
    // `agent_identities` (half passively attached to `fx.ws_a` with multi-KB
    // payloads, half detached; none with active_workspace_entry,
    // worktree_session, or current_run_id).
    let padded_note = "m".repeat(1536);
    fx.db
        .transaction(|tx| {
            let mut insert_identity = tx.prepare(
                "INSERT INTO agent_identities (
                    agent_id, kind, visibility, status, created_at, updated_at, payload_json
                 ) VALUES (?1, 'child', 'private', 'deleted', ?2, ?2, ?3)",
            )?;
            let mut insert_state = tx.prepare(
                "INSERT INTO agent_states (
                    agent_id, status, current_run_id, active_workspace_id, updated_at, payload_json
                 ) VALUES (?1, 'stopped', NULL, NULL, ?2, ?3)",
            )?;
            for idx in 0..5_000usize {
                let sub_id = format!("subagent_retired_{idx:05}");
                let mut ident = AgentIdentityRecord::new(
                    sub_id.clone(),
                    AgentKind::Child,
                    AgentVisibility::Private,
                    AgentOwnership::ParentSupervised,
                    AgentProfilePreset::PrivateChild,
                    None,
                    Some("parent-main".into()),
                );
                ident.incarnation = 1;
                ident.status = AgentRegistryStatus::Deleted;
                insert_identity.execute(params![
                    &sub_id,
                    &now_str,
                    serde_json::to_string(&ident)?,
                ])?;

                let mut state = AgentState::new(sub_id.clone());
                state.status = AgentStatus::Stopped;
                state.last_wake_reason = Some(padded_note.clone());
                if idx % 2 == 0 {
                    state.attached_workspaces =
                        vec![agent_home_workspace_id(&sub_id), fx.ws_a.clone()];
                }
                insert_state
                    .execute(params![&sub_id, &now_str, serde_json::to_string(&state)?,])?;
            }
            Ok(())
        })
        .unwrap();

    // Prove at the SQLite index level that 0 of the 5,000 retired subagents
    // enter `idx_agent_states_workspace_usage_candidates`.
    {
        let conn = fx.db.connection().unwrap();
        let indexed_count: i64 = conn
            .query_row(
                "SELECT count(*)
                 FROM agent_states INDEXED BY idx_agent_states_workspace_usage_candidates
                 WHERE active_workspace_id IS NOT NULL
                    OR current_run_id IS NOT NULL
                    OR CASE
                         WHEN json_valid(payload_json) THEN
                           json_type(payload_json) != 'object'
                           OR json_extract(payload_json, '$.active_workspace_entry') IS NOT NULL
                           OR json_extract(payload_json, '$.worktree_session') IS NOT NULL
                           OR json_extract(payload_json, '$.current_run_id') IS NOT NULL
                         ELSE 1
                       END",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            indexed_count, 0,
            "retired/stopped subagent rows without active selection, worktree session, or open run must not populate idx_agent_states_workspace_usage_candidates"
        );
    }

    let queries: Vec<WorkspaceUsageQuery> = scale_roots
        .iter()
        .map(|root| {
            WorkspaceUsageQuery::for_workspace(&fx.ws_a)
                .with_execution_root(&root.execution_root_id)
        })
        .collect();

    // Warm once, then benchmark evaluating all 200 roots in one display batch
    // against 5,000 retired subagent rows.
    let _ = usage::query_workspace_display_usage_batch(&fx.db, &queries, &[]).unwrap();
    let start = std::time::Instant::now();
    let empty_batch = usage::query_workspace_display_usage_batch(&fx.db, &queries, &[]).unwrap();
    let elapsed = start.elapsed();
    println!(
        "query_workspace_display_usage_batch(200 roots x 5,000 retired subagents) elapsed={elapsed:?}"
    );
    assert_eq!(empty_batch.len(), 200);
    assert!(
        empty_batch.iter().all(WorkspaceUsageView::is_proven_unused),
        "all 200 unused roots must be proven unused"
    );
    assert!(
        elapsed < std::time::Duration::from_millis(250),
        "batched 200-root display usage query must stay millisecond-scale across 5k retired subagents, took {elapsed:?}"
    );

    // Seed mixed active and edge-case state across roots, including passively
    // attached agents omitted from `idx_agent_states_workspace_usage_candidates`
    // that hold open executions:
    for agent_id in ["alice", "bob", "passive-turn-holder", "passive-tool-holder"] {
        fx.upsert_identity(
            agent_id,
            1,
            AgentVisibility::Public,
            AgentRegistryStatus::Active,
        );
    }

    // 1) `alice` holds an ActiveSelection (ExclusiveWrite) on `wt_scale_003`.
    let mut alice_state = AgentState::new("alice");
    alice_state.attached_workspaces = vec![agent_home_workspace_id("alice"), fx.ws_a.clone()];
    alice_state.active_workspace_entry =
        Some(fx.active_entry(&scale_roots[3], WorkspaceAccessMode::ExclusiveWrite));
    fx.upsert_state(&alice_state);

    // 2) `bob` holds a running task on `wt_scale_017`.
    fx.upsert_task(
        "task_bob_scale_017",
        "bob",
        Some(1),
        TaskStatus::Running,
        TaskKind::CommandTask,
        json!({
            "workspace_id": fx.ws_a,
            "execution_root_id": scale_roots[17].execution_root_id,
            "root_generation": "gen_scale_017",
        }),
    );

    // 3) `passive-tool-holder` is passively attached (not in partial index) and
    //    owns a `status = "pending"` tool execution targeting `wt_scale_042`.
    let mut passive_tool_state = AgentState::new("passive-tool-holder");
    passive_tool_state.status = AgentStatus::Stopped;
    passive_tool_state.attached_workspaces = vec![
        agent_home_workspace_id("passive-tool-holder"),
        fx.ws_a.clone(),
    ];
    fx.upsert_state(&passive_tool_state);
    let pending_tool_payload = json!({
        "tool": "run_command",
        "status": "pending",
        "input": { "workdir": scale_roots[42].filesystem_path },
    })
    .to_string();
    fx.db
        .connection()
        .unwrap()
        .execute(
            "INSERT INTO tool_executions (
                evidence_id, agent_id, turn_id, identity_incarnation,
                input_evidence_revision, created_at, kind, payload_json
             ) VALUES ('ev_scale_042', 'passive-tool-holder', 'turn_t', 1, 1, ?1, 'command_execution', ?2)",
            params![&now_str, &pending_tool_payload],
        )
        .unwrap();

    // 4) Live execution observation (`ExitUnknown`) on `wt_scale_099`.
    let live = vec![WorkspaceExecutionObservation {
        execution_id: "exec_live_099".into(),
        holder_agent_id: "alice".into(),
        holder_incarnation: Some(1),
        workspace_id: Some(fx.ws_a.clone()),
        execution_root_id: Some(scale_roots[99].execution_root_id.clone()),
        root_generation: Some("gen_scale_099".into()),
        execution_root_path: Some(scale_roots[99].filesystem_path.clone()),
        intent: Some(WorkspaceUsageIntent::Write),
        state: WorkspaceExecutionState::ExitUnknown,
    }];

    // Both display batch and strict batch across all 200 roots must match
    // strict single-root queries 1:1.
    let mixed_display_batch =
        usage::query_workspace_display_usage_batch(&fx.db, &queries, &live).unwrap();
    let mixed_strict_batch = usage::query_workspace_usage_batch(&fx.db, &queries, &live).unwrap();
    assert_eq!(mixed_display_batch, mixed_strict_batch);
    assert_eq!(mixed_display_batch.len(), queries.len());
    assert_eq!(mixed_display_batch[3].holders.len(), 1);
    assert_eq!(mixed_display_batch[17].holders.len(), 1);
    assert_eq!(mixed_display_batch[42].holders.len(), 1);
    assert_eq!(mixed_display_batch[99].holders.len(), 1);
    assert_eq!(
        mixed_display_batch[99].completeness,
        WorkspaceUsageCompleteness::Incomplete
    );
    assert!(mixed_display_batch[0].is_proven_unused());
    for (idx, query) in queries.iter().enumerate() {
        let single = query_workspace_usage(&fx.db, query, &live).unwrap();
        assert_eq!(
            mixed_display_batch[idx],
            single,
            "batch usage view at index {idx} ({}) must match single-root query exactly",
            query.execution_root_id.as_deref().unwrap_or("<workspace>")
        );
    }

    // 5) `passive-turn-holder` (passively attached, omitted from partial index)
    //    owns a non-terminal `turn_records` row -> PK fallback must correlate
    //    its passive attachment and report `ExecutionAssociationUnknown`.
    let mut passive_turn_state = AgentState::new("passive-turn-holder");
    passive_turn_state.status = AgentStatus::Stopped;
    passive_turn_state.attached_workspaces = vec![
        agent_home_workspace_id("passive-turn-holder"),
        fx.ws_a.clone(),
    ];
    fx.upsert_state(&passive_turn_state);
    fx.db
        .connection()
        .unwrap()
        .execute(
            "INSERT INTO turn_records (
                turn_id, turn_index, agent_id, identity_incarnation,
                input_evidence_revision, terminal_kind, created_at, payload_json
             ) VALUES ('turn_passive_open', 0, 'passive-turn-holder', 1, 1, NULL, ?1, '{}')",
            params![&now_str],
        )
        .unwrap();

    let with_passive_turn =
        usage::query_workspace_display_usage_batch(&fx.db, &queries[..4], &live).unwrap();
    for (idx, view) in with_passive_turn.iter().enumerate() {
        assert_eq!(view.completeness, WorkspaceUsageCompleteness::Incomplete);
        assert!(view.uncertainties.iter().any(|u| matches!(
            u,
            WorkspaceUsageUncertainty::ExecutionAssociationUnknown {
                execution_id,
                source: WorkspaceExecutionSource::DurableTurn,
                holder_agent_id,
                ..
            } if execution_id == "turn_passive_open" && holder_agent_id == "passive-turn-holder"
        )));
        assert_eq!(
            *view,
            query_workspace_usage(&fx.db, &queries[idx], &live).unwrap()
        );
    }

    // 6) Corrupt `agent_states.payload_json` enters the partial index via `ELSE 1`
    //    and fails closed with `MalformedEvidence`.
    fx.db
        .connection()
        .unwrap()
        .execute(
            "INSERT INTO agent_states (
                agent_id, status, current_run_id, active_workspace_id, updated_at, payload_json
             ) VALUES ('corrupt-agent-state', 'idle', NULL, NULL, ?1, '{broken-state')",
            params![&now_str],
        )
        .unwrap();
    let corrupt_batch =
        usage::query_workspace_display_usage_batch(&fx.db, &queries[..2], &[]).unwrap();
    for view in &corrupt_batch {
        assert_eq!(view.completeness, WorkspaceUsageCompleteness::Incomplete);
        assert!(view.uncertainties.iter().any(|u| matches!(
            u,
            WorkspaceUsageUncertainty::MalformedEvidence {
                source,
                record_id,
                ..
            } if source == "agent_states" && record_id == "corrupt-agent-state"
        )));
    }
}

#[test]
fn cleanup_and_batch_queries_preserve_malformed_agent_state_guards_and_query_order_invariance() {
    let fx = UsageFixture::new();
    let now_str = Utc::now().to_rfc3339();
    let conn = fx.db.connection().unwrap();
    let q_a1 = WorkspaceUsageQuery::for_workspace(&fx.ws_a)
        .with_execution_root(&fx.root_a1.execution_root_id);

    // Baseline: both roots are proven unused and cleanup preflight succeeds.
    check_worktree_real_references_on(&conn, &fx.root_a1, &[], WorktreeCleanupAllowance::None)
        .expect("baseline root_a1 must pass cleanup preflight");
    check_worktree_real_references_on(&conn, &fx.root_b1, &[], WorktreeCleanupAllowance::None)
        .expect("baseline root_b1 must pass cleanup preflight");

    // P1 Case 1a: valid JSON object that fails `AgentState` decode (`"id": 123`),
    // with `active_workspace_id = ws_a`, no open executions, no holder filter.
    let col_bound_bad_payload = json!({
        "id": 123,
        "attached_workspaces": [fx.ws_a],
    })
    .to_string();
    conn.execute(
        "INSERT INTO agent_states (
            agent_id, status, current_run_id, active_workspace_id, updated_at, payload_json
         ) VALUES ('bad_json_col_ws', 'idle', NULL, ?1, ?2, ?3)",
        params![&fx.ws_a, &now_str, &col_bound_bad_payload],
    )
    .unwrap();

    let err_1a =
        check_worktree_real_references_on(&conn, &fx.root_a1, &[], WorktreeCleanupAllowance::None)
            .expect_err("column-bound undecodable AgentState JSON must block worktree cleanup");
    let msg_1a = format!("{err_1a:#}");
    assert!(
        msg_1a.contains("incomplete") && msg_1a.contains("bad_json_col_ws"),
        "expected fail-closed refusal naming bad_json_col_ws, got: {msg_1a}"
    );
    for view in [
        query_workspace_usage(&fx.db, &q_a1, &[]).unwrap(),
        usage::query_workspace_display_usage(&fx.db, &q_a1, &[]).unwrap(),
    ] {
        assert_eq!(view.completeness, WorkspaceUsageCompleteness::Incomplete);
        assert!(view.uncertainties.iter().any(|u| matches!(
            u,
            WorkspaceUsageUncertainty::MalformedEvidence { source, record_id, .. }
                if source == "agent_states" && record_id == "bad_json_col_ws"
        )));
    }
    // Unrelated workspace `ws_b` remains unaffected and cleanable!
    check_worktree_real_references_on(&conn, &fx.root_b1, &[], WorktreeCleanupAllowance::None)
        .expect("malformed row scoped to ws_a must not block unrelated ws_b cleanup");
    conn.execute(
        "DELETE FROM agent_states WHERE agent_id = 'bad_json_col_ws'",
        [],
    )
    .unwrap();

    // P1 Case 1b: valid JSON object that fails `AgentState` decode (`"id": 123`),
    // with `active_workspace_id = NULL` (passive attachment only), no open
    // executions, and no holder filter -> strict cleanup and strict usage queries
    // MUST still fail closed!
    conn.execute(
        "INSERT INTO agent_states (
            agent_id, status, current_run_id, active_workspace_id, updated_at, payload_json
         ) VALUES ('bad_json_passive_attached', 'stopped', NULL, NULL, ?1, ?2)",
        params![&now_str, &col_bound_bad_payload],
    )
    .unwrap();
    let err_1b =
        check_worktree_real_references_on(&conn, &fx.root_a1, &[], WorktreeCleanupAllowance::None)
            .expect_err("passive-attached undecodable AgentState JSON must block worktree cleanup");
    let msg_1b = format!("{err_1b:#}");
    assert!(
        msg_1b.contains("incomplete") && msg_1b.contains("bad_json_passive_attached"),
        "expected fail-closed refusal naming bad_json_passive_attached, got: {msg_1b}"
    );
    let strict_view_1b = query_workspace_usage(&fx.db, &q_a1, &[]).unwrap();
    assert_eq!(
        strict_view_1b.completeness,
        WorkspaceUsageCompleteness::Incomplete
    );
    assert!(strict_view_1b.uncertainties.iter().any(|u| matches!(
        u,
        WorkspaceUsageUncertainty::MalformedEvidence { source, record_id, .. }
            if source == "agent_states" && record_id == "bad_json_passive_attached"
    )));
    check_worktree_real_references_on(&conn, &fx.root_b1, &[], WorktreeCleanupAllowance::None)
        .expect("passive malformed row attached only to ws_a must not block ws_b cleanup");
    conn.execute(
        "DELETE FROM agent_states WHERE agent_id = 'bad_json_passive_attached'",
        [],
    )
    .unwrap();

    // P1 Case 2: SQL column `active_workspace_id` points to OTHER workspace `ws_b`,
    // while a damaged `active_workspace_entry` in `payload_json` points to target
    // `root_a1` -> candidate MUST NOT be dropped by column filtering!
    let mismatched_col_root_payload = json!({
        "id": 123,
        "active_workspace_entry": {
            "workspace_id": fx.ws_b,
            "execution_root_id": fx.root_a1.execution_root_id,
            "execution_root": fx.root_a1.filesystem_path,
        }
    })
    .to_string();
    conn.execute(
        "INSERT INTO agent_states (
            agent_id, status, current_run_id, active_workspace_id, updated_at, payload_json
         ) VALUES ('bad_col_mismatch_target_root', 'idle', NULL, ?1, ?2, ?3)",
        params![&fx.ws_b, &now_str, &mismatched_col_root_payload],
    )
    .unwrap();

    let err_2 =
        check_worktree_real_references_on(&conn, &fx.root_a1, &[], WorktreeCleanupAllowance::None)
            .expect_err("damaged active_workspace_entry targeting root_a1 must block cleanup even when active_workspace_id column names ws_b");
    let msg_2 = format!("{err_2:#}");
    assert!(
        msg_2.contains("incomplete") && msg_2.contains("bad_col_mismatch_target_root"),
        "expected fail-closed refusal naming bad_col_mismatch_target_root, got: {msg_2}"
    );
    for view in [
        query_workspace_usage(&fx.db, &q_a1, &[]).unwrap(),
        usage::query_workspace_display_usage(&fx.db, &q_a1, &[]).unwrap(),
        query_workspace_usage(&fx.db, &WorkspaceUsageQuery::for_workspace(&fx.ws_a), &[]).unwrap(),
        usage::query_workspace_display_usage(
            &fx.db,
            &WorkspaceUsageQuery::for_workspace(&fx.ws_a),
            &[],
        )
        .unwrap(),
    ] {
        assert_eq!(view.completeness, WorkspaceUsageCompleteness::Incomplete);
        assert!(view.uncertainties.iter().any(|u| matches!(
            u,
            WorkspaceUsageUncertainty::MalformedEvidence { source, record_id, .. }
                if source == "agent_states" && record_id == "bad_col_mismatch_target_root"
        )));
    }
    conn.execute(
        "DELETE FROM agent_states WHERE agent_id = 'bad_col_mismatch_target_root'",
        [],
    )
    .unwrap();

    // P2: Batch order invariance `[A, B]` vs `[B, A]` and exact single-query parity
    // when query A loads a malformed passive row via `holder_agent_id` filter that
    // does not apply to unrelated workspace query B.
    let holder_only_bad_payload = json!({
        "id": 123,
        "attached_workspaces": [fx.ws_a],
    })
    .to_string();
    conn.execute(
        "INSERT INTO agent_states (
            agent_id, status, current_run_id, active_workspace_id, updated_at, payload_json
         ) VALUES ('holder_filter_bad', 'stopped', NULL, NULL, ?1, ?2)",
        params![&now_str, &holder_only_bad_payload],
    )
    .unwrap();

    let q_a_holder =
        WorkspaceUsageQuery::for_workspace(&fx.ws_a).with_holder("holder_filter_bad", None);
    let q_b_unrelated = WorkspaceUsageQuery::for_workspace(&fx.ws_b)
        .with_execution_root(&fx.root_b1.execution_root_id);

    // Direct concrete assertions before batching:
    let single_strict_a = query_workspace_usage(&fx.db, &q_a_holder, &[]).unwrap();
    let single_strict_b = query_workspace_usage(&fx.db, &q_b_unrelated, &[]).unwrap();
    let single_display_a = usage::query_workspace_display_usage(&fx.db, &q_a_holder, &[]).unwrap();
    let single_display_b =
        usage::query_workspace_display_usage(&fx.db, &q_b_unrelated, &[]).unwrap();

    assert_eq!(
        single_strict_a.completeness,
        WorkspaceUsageCompleteness::Incomplete
    );
    assert_eq!(single_strict_a.uncertainties.len(), 1);
    assert_eq!(single_strict_a, single_display_a);

    assert_eq!(
        single_strict_b.completeness,
        WorkspaceUsageCompleteness::Complete
    );
    assert!(single_strict_b.uncertainties.is_empty());
    assert!(single_strict_b.is_proven_unused());
    assert_eq!(single_strict_b, single_display_b);

    // Evaluate `[A, B]` vs `[B, A]` in both Strict and Display batch modes.
    let strict_ab = usage::query_workspace_usage_batch(
        &fx.db,
        &[q_a_holder.clone(), q_b_unrelated.clone()],
        &[],
    )
    .unwrap();
    let strict_ba = usage::query_workspace_usage_batch(
        &fx.db,
        &[q_b_unrelated.clone(), q_a_holder.clone()],
        &[],
    )
    .unwrap();
    assert_eq!(
        strict_ab,
        vec![single_strict_a.clone(), single_strict_b.clone()]
    );
    assert_eq!(
        strict_ba,
        vec![single_strict_b.clone(), single_strict_a.clone()]
    );

    let display_ab = usage::query_workspace_display_usage_batch(
        &fx.db,
        &[q_a_holder.clone(), q_b_unrelated.clone()],
        &[],
    )
    .unwrap();
    let display_ba = usage::query_workspace_display_usage_batch(
        &fx.db,
        &[q_b_unrelated.clone(), q_a_holder.clone()],
        &[],
    )
    .unwrap();
    assert_eq!(
        display_ab,
        vec![single_display_a.clone(), single_display_b.clone()]
    );
    assert_eq!(
        display_ba,
        vec![single_display_b.clone(), single_display_a.clone()]
    );
}

#[test]
fn check_worktree_real_references_decouples_from_completed_tool_execution_history_and_preserves_pending_and_corrupt_guards(
) {
    let fx = UsageFixture::new();
    fx.upsert_identity(
        "alice",
        1,
        AgentVisibility::Public,
        AgentRegistryStatus::Active,
    );

    // Attach alice passively to ws_a so any pending or corrupt tool_executions
    // row owned by alice is in scope for root_a1 safety checks.
    let mut alice_state = AgentState::new("alice");
    alice_state.attached_workspaces = vec![agent_home_workspace_id("alice"), fx.ws_a.clone()];
    alice_state.active_workspace_entry = None;
    fx.upsert_state(&alice_state);

    let now_str = Utc::now().to_rfc3339();
    let padded_output = "x".repeat(1536);
    let root_path_str = fx.root_a1.filesystem_path.to_string_lossy().into_owned();

    // Bulk-seed 12,000 terminal tool_executions (pointing at root_a1), 2,000
    // terminal tasks, and 2,000 terminal turn_records in a single setup transaction.
    fx.db
        .transaction(|tx| {
            {
                let mut insert_tool = tx.prepare(
                    "INSERT INTO tool_executions (
                        evidence_id, agent_id, turn_id, identity_incarnation,
                        input_evidence_revision, created_at, kind, payload_json
                     ) VALUES (?1, 'alice', 'turn_hist', 1, 1, ?2, 'command_execution', ?3)",
                )?;
                let terminal_statuses = ["success", "error", "interrupted", "deferred"];
                for idx in 0..12_000usize {
                    let status = terminal_statuses[idx % terminal_statuses.len()];
                    let payload = format!(
                        r#"{{"tool":"run_command","status":"{status}","input":{{"workdir":{root_json}}},"output":"{padded_output}"}}"#,
                        root_json = serde_json::to_string(&root_path_str)?,
                    );
                    insert_tool.execute(params![
                        format!("ev_hist_{idx:06}"),
                        &now_str,
                        payload
                    ])?;
                }
            }
            {
                let mut insert_task = tx.prepare(
                    "INSERT INTO tasks (
                        task_id, owner_agent_id, identity_incarnation, task_publication_revision,
                        task_birth_seq, kind, status, revision, created_at, updated_at, payload_json
                     ) VALUES (?1, 'alice', 1, 1, 1, 'command_task', ?2, 1, ?3, ?3, ?4)",
                )?;
                let terminal_task_statuses = ["completed", "failed", "cancelled", "interrupted"];
                let task_payload = json!({
                    "id": "task_hist",
                    "agent_id": "alice",
                    "kind": "command_task",
                    "status": "completed",
                    "created_at": now_str,
                    "updated_at": now_str,
                    "detail": {
                        "workspace_id": fx.ws_a,
                        "execution_root_id": fx.root_a1.execution_root_id,
                        "root_generation": "gen_a1",
                    }
                })
                .to_string();
                for idx in 0..2_000usize {
                    let status = terminal_task_statuses[idx % terminal_task_statuses.len()];
                    insert_task.execute(params![
                        format!("task_hist_{idx:05}"),
                        status,
                        &now_str,
                        &task_payload
                    ])?;
                }
            }
            {
                let mut insert_turn = tx.prepare(
                    "INSERT INTO turn_records (
                        turn_id, turn_index, agent_id, identity_incarnation,
                        input_evidence_revision, terminal_kind, created_at, completed_at, payload_json
                     ) VALUES (?1, ?2, 'alice', 1, 1, 'completed', ?3, ?3, '{}')",
                )?;
                for idx in 0..2_000usize {
                    insert_turn.execute(params![
                        format!("turn_hist_{idx:05}"),
                        idx as i64,
                        &now_str
                    ])?;
                }
            }
            Ok(())
        })
        .unwrap();

    let conn = fx.db.connection().unwrap();

    // Prove at the SQLite index level that 0 of the 12,000 terminal rows enter
    // `idx_tool_executions_pending_candidates`.
    let indexed_candidate_count: i64 = conn
        .query_row(
            "SELECT count(*)
             FROM tool_executions INDEXED BY idx_tool_executions_pending_candidates
             WHERE CASE WHEN json_valid(payload_json)
                   THEN json_extract(payload_json, '$.status') = 'pending'
                   ELSE 1 END",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        indexed_candidate_count, 0,
        "terminal tool_executions rows must not populate idx_tool_executions_pending_candidates"
    );

    // Warm statement cache once, then measure single-check latency against the
    // 12,000-row tool_executions + 2,000-row tasks/turns history.
    check_worktree_real_references_on(&conn, &fx.root_a1, &[], WorktreeCleanupAllowance::None)
        .unwrap();

    let start = std::time::Instant::now();
    check_worktree_real_references_on(&conn, &fx.root_a1, &[], WorktreeCleanupAllowance::None)
        .unwrap();
    let elapsed = start.elapsed();
    println!(
        "check_worktree_real_references_on(12k tool_executions + 2k tasks + 2k turns) elapsed={elapsed:?}"
    );
    assert!(
        elapsed < std::time::Duration::from_millis(200),
        "indexed check_worktree_real_references_on must remain millisecond-scale despite 12k historical tool_executions, took {elapsed:?}"
    );

    // 1. A live `status = "pending"` tool execution referencing root_a1 must still block cleanup.
    let pending_payload = json!({
        "tool": "run_command",
        "status": "pending",
        "input": { "workdir": root_path_str },
    })
    .to_string();
    conn.execute(
        "INSERT INTO tool_executions (
            evidence_id, agent_id, turn_id, created_at, kind, payload_json
         ) VALUES ('ev_pending_live', 'alice', 'turn_live', ?1, 'command_execution', ?2)",
        params![&now_str, &pending_payload],
    )
    .unwrap();

    let pending_err =
        check_worktree_real_references_on(&conn, &fx.root_a1, &[], WorktreeCleanupAllowance::None)
            .expect_err("pending tool execution on root_a1 must block worktree cleanup");
    let pending_msg = format!("{pending_err:#}");
    assert!(
        pending_msg.contains("ev_pending_live") && pending_msg.contains("DurablePendingTool"),
        "expected DurablePendingTool refusal for ev_pending_live, got: {pending_msg}"
    );

    // Settling the pending tool execution to `"success"` unblocks cleanup immediately.
    let settled_payload = json!({
        "tool": "run_command",
        "status": "success",
        "input": { "workdir": root_path_str },
    })
    .to_string();
    conn.execute(
        "UPDATE tool_executions SET payload_json = ?1 WHERE evidence_id = 'ev_pending_live'",
        params![&settled_payload],
    )
    .unwrap();
    check_worktree_real_references_on(&conn, &fx.root_a1, &[], WorktreeCleanupAllowance::None)
        .expect("settled tool execution must no longer block worktree cleanup");

    // 2. Corrupt `payload_json` remains writable with the partial index and fails closed
    //    with `MalformedEvidence` instead of silently disappearing from the index.
    conn.execute(
        "INSERT INTO tool_executions (
            evidence_id, agent_id, turn_id, created_at, kind, payload_json
         ) VALUES ('ev_corrupt_json', 'alice', 'turn_corrupt', ?1, 'command_execution', '{malformed')",
        params![&now_str],
    )
    .expect("partial index must allow writing malformed JSON rows without SQLite index error");

    let corrupt_err =
        check_worktree_real_references_on(&conn, &fx.root_a1, &[], WorktreeCleanupAllowance::None)
            .expect_err("corrupt tool_executions row for attached agent must fail closed");
    let corrupt_msg = format!("{corrupt_err:#}");
    assert!(
        corrupt_msg.contains("incomplete") && corrupt_msg.contains("ev_corrupt_json"),
        "expected fail-closed incomplete usage error mentioning ev_corrupt_json, got: {corrupt_msg}"
    );

    let q_a1 = WorkspaceUsageQuery::for_workspace(&fx.ws_a)
        .with_execution_root(&fx.root_a1.execution_root_id);
    let corrupt_view = query_workspace_usage_on(&conn, &q_a1, &[]).unwrap();
    assert_eq!(
        corrupt_view.completeness,
        WorkspaceUsageCompleteness::Incomplete
    );
    assert!(corrupt_view.uncertainties.iter().any(|u| matches!(
        u,
        WorkspaceUsageUncertainty::MalformedEvidence {
            source,
            record_id,
            ..
        } if source == "tool_executions" && record_id == "ev_corrupt_json"
    )));
}
