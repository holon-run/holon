use super::*;
use crate::{
    config::AppConfig,
    host::RuntimeHost,
    provider::StubProvider,
    runtime::workspace_control::{
        ExistingWorktreePolicy, WorkspaceSwitchAccessRequest, WorkspaceSwitchTarget,
        WorktreeBranchPolicy,
    },
    runtime_db::RuntimeDb,
    system::{
        WorkspaceAccessMode, WorkspaceEffectiveAccess, WorkspaceProjectionKind,
        WorkspaceUsageIntent,
    },
    tool::tools::{switch_workspace, use_workspace},
    types::{
        agent_home_workspace_id, ActiveWorkspaceEntry, AgentState, AgentStatus, AuthorityClass,
        ControlAction, WorkspaceCapabilities, WorkspaceOccupancyRecord, WorkspaceServerSemantics,
    },
};
use chrono::Utc;
use serde_json::json;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use tempfile::tempdir;

fn init_git_repo(path: &Path) {
    std::fs::create_dir_all(path).unwrap();
    for args in [
        &["init", "-b", "main"][..],
        &["config", "user.name", "Holon Test"][..],
        &["config", "user.email", "holon-test@example.com"][..],
        &["commit", "--allow-empty", "-m", "initial"][..],
    ] {
        let output = Command::new("git")
            .args(args)
            .current_dir(path)
            .output()
            .expect("git command should run");
        assert!(
            output.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

fn host_config(home: &Path) -> AppConfig {
    std::fs::write(
        home.join("config.json"),
        r#"{"model":{"default":"openai/gpt-5.4"}}"#,
    )
    .unwrap();
    AppConfig::load_with_home(Some(home.to_path_buf())).unwrap()
}

fn new_host(config: AppConfig) -> RuntimeHost {
    RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("unused"))).unwrap()
}

/// Raw snapshot of every row in legacy `workspace_occupancies`, ordered
/// deterministically so before/after upgrade assertions prove zero inserts,
/// updates, or deletes.
fn snapshot_workspace_occupancies(
    db: &RuntimeDb,
) -> Vec<(
    String,
    String,
    String,
    String,
    String,
    String,
    Option<String>,
    String,
)> {
    db.with_read(|conn| {
        let mut stmt = conn.prepare(
            "SELECT occupancy_id, execution_root_id, workspace_id, holder_agent_id, \
                    access_mode, acquired_at, released_at, payload_json \
             FROM workspace_occupancies \
             ORDER BY occupancy_id",
        )?;
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                    row.get(7)?,
                ))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    })
    .unwrap()
}

fn sqlite_user_version(db: &RuntimeDb) -> i64 {
    db.connection()
        .unwrap()
        .query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
        .unwrap()
}

#[tokio::test]
async fn concurrent_writers_and_readers_coexist_across_roots_restart_and_preserve_cleanup_guards() {
    let home = tempdir().unwrap();
    let repo_dir = tempdir().unwrap();
    let repo_path = repo_dir.path().join("shared-repo");
    init_git_repo(&repo_path);

    let config = host_config(home.path());
    let host = new_host(config.clone());
    let workspace = host.ensure_workspace_entry(repo_path.clone()).unwrap();

    host.create_named_agent("writer-a", None).await.unwrap();
    host.create_named_agent("writer-b", None).await.unwrap();
    host.create_named_agent("reader-c", None).await.unwrap();
    host.create_named_agent("unauthorized-d", None)
        .await
        .unwrap();

    let writer_a = host.get_public_agent("writer-a").await.unwrap();
    let writer_b = host.get_public_agent("writer-b").await.unwrap();
    let reader_c = host.get_public_agent("reader-c").await.unwrap();
    let unauthorized_d = host.get_public_agent("unauthorized-d").await.unwrap();

    for rt in [&writer_a, &writer_b, &reader_c] {
        rt.attach_workspace(&workspace).await.unwrap();
    }

    // 1. Two authorized writers concurrently select the same canonical root
    //    without queueing, rejecting, or prompting.
    let (res_a, res_b) = tokio::join!(
        writer_a.switch_workspace_with_access(
            WorkspaceSwitchTarget::WorkspaceId(workspace.workspace_id.clone()),
            None,
            WorkspaceSwitchAccessRequest {
                intent: Some(WorkspaceUsageIntent::Write),
                exclusive: Some(false),
                legacy_access_mode: None,
            },
            true,
        ),
        writer_b.switch_workspace_with_access(
            WorkspaceSwitchTarget::WorkspaceId(workspace.workspace_id.clone()),
            None,
            WorkspaceSwitchAccessRequest {
                intent: Some(WorkspaceUsageIntent::Write),
                exclusive: Some(false),
                legacy_access_mode: None,
            },
            true,
        ),
    );
    let res_a = res_a.expect("writer-a should succeed");
    let res_b = res_b.expect("writer-b should succeed concurrently");
    assert_eq!(res_a.intent, Some(WorkspaceUsageIntent::Write));
    assert_eq!(res_a.exclusive, Some(false));
    assert_eq!(
        res_a.effective_access,
        Some(WorkspaceEffectiveAccess::ReadWrite)
    );
    assert!(
        res_a.access_mode.is_none(),
        "new write responses must never emit legacy exclusive_write"
    );
    assert_eq!(res_b.intent, Some(WorkspaceUsageIntent::Write));
    assert_eq!(res_b.exclusive, Some(false));
    assert!(res_b.access_mode.is_none());

    // 2. Reader coexists on the same root with ReadOnly effective access.
    let res_c = reader_c
        .switch_workspace_with_access(
            WorkspaceSwitchTarget::WorkspaceId(workspace.workspace_id.clone()),
            None,
            WorkspaceSwitchAccessRequest {
                intent: Some(WorkspaceUsageIntent::Read),
                exclusive: Some(false),
                legacy_access_mode: None,
            },
            true,
        )
        .await
        .expect("reader-c should coexist with concurrent writers");
    assert_eq!(res_c.intent, Some(WorkspaceUsageIntent::Read));
    assert_eq!(res_c.exclusive, Some(false));
    assert_eq!(
        res_c.effective_access,
        Some(WorkspaceEffectiveAccess::ReadOnly)
    );
    assert_eq!(res_c.access_mode, Some(WorkspaceAccessMode::SharedRead));

    // 3. Usage view exposes intent, exclusive=false, concurrent-writer warning,
    //    and capability proof while leaving legacy occupancies empty.
    let state_a = writer_a.workspace_state_result().await.unwrap();
    assert_eq!(
        state_a.workspace_capabilities,
        Some(WorkspaceCapabilities::current())
    );
    assert_eq!(
        state_a.server_semantics(),
        WorkspaceServerSemantics::NonExclusiveMultiWriter
    );
    assert!(state_a.occupancies.is_empty());
    let active_a = state_a.active.as_ref().expect("writer-a active");
    assert_eq!(active_a.intent, Some(WorkspaceUsageIntent::Write));
    assert_eq!(active_a.exclusive, Some(false));
    assert_eq!(
        active_a.effective_access,
        Some(WorkspaceEffectiveAccess::ReadWrite)
    );
    assert!(active_a.access_mode.is_none());
    let canonical_usage = state_a
        .usage
        .iter()
        .find(|u| u.execution_root_id.as_deref() == Some(res_a.execution_root_id.as_str()))
        .expect("canonical root should appear in derived usage view");
    assert!(!canonical_usage.exclusive);
    assert!(
        canonical_usage.concurrent_write_warning.is_some(),
        "two concurrent writers must trigger advisory concurrent-write warning"
    );
    assert!(canonical_usage
        .holders
        .iter()
        .any(|h| h.agent_id == "writer-a" && h.intent == WorkspaceUsageIntent::Write));
    assert!(canonical_usage
        .holders
        .iter()
        .any(|h| h.agent_id == "writer-b" && h.intent == WorkspaceUsageIntent::Write));
    assert!(canonical_usage
        .holders
        .iter()
        .any(|h| h.agent_id == "reader-c" && h.intent == WorkspaceUsageIntent::Read));

    // 4. Unauthorized agent and missing root protections stay enforced.
    assert!(
        unauthorized_d
            .switch_workspace_with_access(
                WorkspaceSwitchTarget::WorkspaceId(workspace.workspace_id.clone()),
                None,
                WorkspaceSwitchAccessRequest {
                    intent: Some(WorkspaceUsageIntent::Write),
                    exclusive: Some(false),
                    legacy_access_mode: None,
                },
                true,
            )
            .await
            .is_err(),
        "unattached agent must still be rejected"
    );
    assert!(
        writer_a
            .switch_workspace_with_access(
                WorkspaceSwitchTarget::ExecutionRootId(
                    "git_worktree_root:missing:nonexistent".into()
                ),
                None,
                WorkspaceSwitchAccessRequest::default(),
                true,
            )
            .await
            .is_err(),
        "missing execution root must still be rejected"
    );

    // 5. Two writers concurrently select the same linked Git worktree root,
    //    and RemoveWorktree cleanup protection STILL blocks while the peer
    //    holds an active selection (with zero rows in workspace_occupancies).
    let created = writer_a
        .create_worktree_for_workspace(
            &workspace.workspace_id,
            "shared-wt-5844",
            "HEAD",
            Some("shared-wt"),
            true,
            ExistingWorktreePolicy::Reuse,
            None,
        )
        .await
        .expect("create worktree should succeed");
    let wt_root_id = created
        .execution_root_id
        .clone()
        .expect("worktree execution_root_id");

    let wt_switch_b = writer_b
        .switch_workspace_with_access(
            WorkspaceSwitchTarget::ExecutionRootId(wt_root_id.clone()),
            None,
            WorkspaceSwitchAccessRequest {
                intent: Some(WorkspaceUsageIntent::Write),
                exclusive: Some(false),
                legacy_access_mode: None,
            },
            true,
        )
        .await
        .expect("second writer on same linked worktree must succeed concurrently");
    assert_eq!(wt_switch_b.execution_root_id, wt_root_id);
    assert_eq!(wt_switch_b.intent, Some(WorkspaceUsageIntent::Write));
    assert_eq!(wt_switch_b.exclusive, Some(false));
    assert!(
        wt_switch_b.concurrent_write_warning.is_some(),
        "second writer joining an already-written worktree must receive concurrent_write_warning"
    );

    // Destructive RemoveWorktree must STILL refuse while writer-b holds the worktree.
    let remove_err = writer_a
        .remove_worktree(
            Some(&wt_root_id),
            None,
            Some("canonical"),
            WorktreeBranchPolicy::Keep,
            None,
        )
        .await
        .expect_err("RemoveWorktree must still refuse while another writer references the root");
    assert!(
        remove_err.to_string().contains("in use")
            || remove_err.to_string().contains("referenced")
            || remove_err.to_string().contains("active")
            || remove_err.to_string().contains("writer-b"),
        "unexpected RemoveWorktree error: {remove_err:#}"
    );
    assert!(
        created.worktree_path.as_ref().unwrap().exists(),
        "blocked RemoveWorktree must preserve worktree directory on disk"
    );

    // Zero rows written to legacy workspace_occupancies.
    assert!(
        snapshot_workspace_occupancies(host.runtime_db()).is_empty(),
        "new multi-writer operations must write zero rows to workspace_occupancies"
    );

    // 6. Restart host on the same SQLite DB and verify consistent recovery.
    host.shutdown().await.unwrap();
    let restarted = new_host(config);
    let restarted_a = restarted.get_public_agent("writer-a").await.unwrap();
    let restarted_b = restarted.get_public_agent("writer-b").await.unwrap();
    let state_a_after = restarted_a.workspace_state_result().await.unwrap();
    let state_b_after = restarted_b.workspace_state_result().await.unwrap();
    assert_eq!(
        state_a_after.active.as_ref().unwrap().execution_root_id,
        wt_root_id
    );
    assert_eq!(
        state_b_after.active.as_ref().unwrap().execution_root_id,
        wt_root_id
    );
    assert_eq!(
        state_a_after.active.as_ref().unwrap().intent,
        Some(WorkspaceUsageIntent::Write)
    );
    assert_eq!(
        state_a_after.active.as_ref().unwrap().exclusive,
        Some(false)
    );
    assert!(
        state_a_after
            .usage
            .iter()
            .find(|u| u.execution_root_id.as_deref() == Some(wt_root_id.as_str()))
            .and_then(|u| u.concurrent_write_warning.as_ref())
            .is_some(),
        "concurrent_write_warning must survive restart"
    );
    assert!(
        snapshot_workspace_occupancies(restarted.runtime_db()).is_empty(),
        "restart must not write legacy workspace_occupancies rows"
    );
    restarted.shutdown().await.unwrap();
}

#[tokio::test]
async fn legacy_db_upgrade_preserves_occupancy_rows_rechecks_grants_and_allows_concurrent_writes() {
    let home = tempdir().unwrap();
    let repo_dir = tempdir().unwrap();
    let repo_path = repo_dir.path().join("legacy-repo");
    init_git_repo(&repo_path);

    let config = host_config(home.path());
    let initial_host = new_host(config.clone());
    let workspace = initial_host
        .ensure_workspace_entry(repo_path.clone())
        .unwrap();
    let root_id = format!("canonical_root:{}", workspace.workspace_id);

    initial_host
        .create_named_agent("legacy-writer", None)
        .await
        .unwrap();
    initial_host
        .create_named_agent("legacy-reader", None)
        .await
        .unwrap();
    initial_host
        .create_named_agent("legacy-unattached", None)
        .await
        .unwrap();
    initial_host
        .create_named_agent("new-writer", None)
        .await
        .unwrap();

    // Attach workspace only to legacy-writer, legacy-reader, and new-writer
    // (deliberately NOT to legacy-unattached).
    for id in ["legacy-writer", "legacy-reader", "new-writer"] {
        let rt = initial_host.get_public_agent(id).await.unwrap();
        rt.attach_workspace(&workspace).await.unwrap();
    }

    let db = initial_host.runtime_db().clone();
    let schema_version_before = sqlite_user_version(&db);

    // Seed pre-#5844 legacy DB state: legacy occupancy rows + legacy active
    // selections carrying `exclusive_write` / `shared_read` + `occupancy_id`.
    let now = Utc::now();
    let legacy_writer_occ = WorkspaceOccupancyRecord {
        occupancy_id: "occ_legacy_writer_1".into(),
        execution_root_id: root_id.clone(),
        workspace_id: workspace.workspace_id.clone(),
        holder_agent_id: "legacy-writer".into(),
        access_mode: WorkspaceAccessMode::ExclusiveWrite,
        acquired_at: now,
        released_at: None,
    };
    let legacy_reader_occ = WorkspaceOccupancyRecord {
        occupancy_id: "occ_legacy_reader_1".into(),
        execution_root_id: root_id.clone(),
        workspace_id: workspace.workspace_id.clone(),
        holder_agent_id: "legacy-reader".into(),
        access_mode: WorkspaceAccessMode::SharedRead,
        acquired_at: now,
        released_at: None,
    };
    db.workspace_occupancies()
        .upsert(&legacy_writer_occ)
        .unwrap();
    db.workspace_occupancies()
        .upsert(&legacy_reader_occ)
        .unwrap();

    let seed_state = |agent_id: &str,
                      attached: bool,
                      access_mode: WorkspaceAccessMode,
                      occupancy_id: Option<&str>| {
        let mut st = db
            .agent_states()
            .latest(agent_id)
            .unwrap()
            .unwrap_or_else(|| AgentState::new(agent_id));
        st.status = AgentStatus::AwakeIdle;
        st.attached_workspaces = if attached {
            vec![
                agent_home_workspace_id(agent_id),
                workspace.workspace_id.clone(),
            ]
        } else {
            vec![agent_home_workspace_id(agent_id)]
        };
        st.active_workspace_entry = Some(ActiveWorkspaceEntry {
            workspace_id: workspace.workspace_id.clone(),
            workspace_anchor: workspace.workspace_anchor.clone(),
            execution_root_id: root_id.clone(),
            execution_root: workspace.workspace_anchor.clone(),
            projection_kind: WorkspaceProjectionKind::CanonicalRoot,
            access_mode,
            cwd: workspace.workspace_anchor.clone(),
            occupancy_id: occupancy_id.map(str::to_owned),
            projection_metadata: None,
        });
        db.transaction(|tx| {
            crate::runtime_db::evidence::upsert_agent_state_tx(tx, &st).map(|_| ())
        })
        .unwrap();
    };
    seed_state(
        "legacy-writer",
        true,
        WorkspaceAccessMode::ExclusiveWrite,
        Some("occ_legacy_writer_1"),
    );
    seed_state(
        "legacy-reader",
        true,
        WorkspaceAccessMode::SharedRead,
        Some("occ_legacy_reader_1"),
    );
    seed_state(
        "legacy-unattached",
        false,
        WorkspaceAccessMode::ExclusiveWrite,
        None,
    );

    let occ_snapshot_before = snapshot_workspace_occupancies(&db);
    assert_eq!(occ_snapshot_before.len(), 2);

    // Simulate binary upgrade: shut down and open a brand new RuntimeHost on the
    // exact same SQLite database without any bulk migration.
    initial_host.shutdown().await.unwrap();
    let upgraded_host = new_host(config.clone());

    let legacy_writer = upgraded_host
        .get_public_agent("legacy-writer")
        .await
        .unwrap();
    let legacy_reader = upgraded_host
        .get_public_agent("legacy-reader")
        .await
        .unwrap();
    let legacy_unattached = upgraded_host
        .get_public_agent("legacy-unattached")
        .await
        .unwrap();
    let new_writer = upgraded_host.get_public_agent("new-writer").await.unwrap();

    // 1. Historical `exclusive_write` (attached) decodes as non-exclusive write
    //    intent + ReadWrite effective access, never emitting exclusive_write on wire.
    let writer_state = legacy_writer.workspace_state_result().await.unwrap();
    let writer_active = writer_state.active.as_ref().unwrap();
    assert_eq!(writer_active.intent, Some(WorkspaceUsageIntent::Write));
    assert_eq!(writer_active.exclusive, Some(false));
    assert_eq!(
        writer_active.effective_access,
        Some(WorkspaceEffectiveAccess::ReadWrite)
    );
    assert!(
        writer_active.access_mode.is_none(),
        "upgraded wire projection must not emit legacy exclusive_write"
    );

    // 2. Historical `shared_read` stays ReadOnly (never expanded to write).
    let reader_state = legacy_reader.workspace_state_result().await.unwrap();
    let reader_active = reader_state.active.as_ref().unwrap();
    assert_eq!(reader_active.intent, Some(WorkspaceUsageIntent::Read));
    assert_eq!(reader_active.exclusive, Some(false));
    assert_eq!(
        reader_active.effective_access,
        Some(WorkspaceEffectiveAccess::ReadOnly)
    );
    assert_eq!(
        reader_active.access_mode,
        Some(WorkspaceAccessMode::SharedRead)
    );

    // 3. Historical `exclusive_write` without attachment is re-checked against
    //    current grants -> Unauthorized (never expands stale grants).
    let unattached_state = legacy_unattached.workspace_state_result().await.unwrap();
    let unattached_active = unattached_state.active.as_ref().unwrap();
    assert_eq!(unattached_active.intent, Some(WorkspaceUsageIntent::Write));
    assert_eq!(
        unattached_active.effective_access,
        Some(WorkspaceEffectiveAccess::Unauthorized)
    );

    // 4. New writer concurrently joins the root that has a legacy occupancy row.
    let join_res = new_writer
        .switch_workspace_with_access(
            WorkspaceSwitchTarget::WorkspaceId(workspace.workspace_id.clone()),
            None,
            WorkspaceSwitchAccessRequest {
                intent: Some(WorkspaceUsageIntent::Write),
                exclusive: Some(false),
                legacy_access_mode: None,
            },
            true,
        )
        .await
        .expect("new writer must succeed concurrently alongside legacy-writer");
    assert_eq!(join_res.intent, Some(WorkspaceUsageIntent::Write));
    assert_eq!(join_res.exclusive, Some(false));
    assert!(join_res.access_mode.is_none());
    assert!(join_res.concurrent_write_warning.is_some());

    // 5. Stop + restart legacy-writer and verify legacy `workspace_occupancies`
    //    table and SQLite schema version remain byte-for-byte identical.
    legacy_writer.control(ControlAction::Stop).await.unwrap();
    upgraded_host.shutdown().await.unwrap();

    let after_restart = new_host(config);
    let occ_snapshot_after = snapshot_workspace_occupancies(after_restart.runtime_db());
    let schema_version_after = sqlite_user_version(after_restart.runtime_db());
    assert_eq!(
        schema_version_before, schema_version_after,
        "#5844 must not alter SQLite schema version"
    );
    assert_eq!(
        occ_snapshot_before, occ_snapshot_after,
        "#5844 must not insert, update, or delete any rows in legacy workspace_occupancies"
    );
    after_restart.shutdown().await.unwrap();
}

#[tokio::test]
async fn online_exclusivity_requests_and_unnegotiated_use_workspace_reject_before_mutation() {
    let home = tempdir().unwrap();
    let repo_dir = tempdir().unwrap();
    let repo_a = repo_dir.path().join("repo-a");
    let repo_b = repo_dir.path().join("repo-b");
    init_git_repo(&repo_a);
    init_git_repo(&repo_b);

    let config = host_config(home.path());
    let host = new_host(config);
    let ws_a = host.ensure_workspace_entry(repo_a.clone()).unwrap();
    let ws_b = host.ensure_workspace_entry(repo_b.clone()).unwrap();

    let runtime = host.default_runtime().await.unwrap();
    let agent_id = runtime.agent_id().await.unwrap();
    runtime.attach_workspace(&ws_a).await.unwrap();
    runtime.attach_workspace(&ws_b).await.unwrap();

    // Establish initial read-only state on ws_a.
    runtime
        .switch_workspace_with_access(
            WorkspaceSwitchTarget::WorkspaceId(ws_a.workspace_id.clone()),
            None,
            WorkspaceSwitchAccessRequest {
                intent: Some(WorkspaceUsageIntent::Read),
                exclusive: Some(false),
                legacy_access_mode: None,
            },
            true,
        )
        .await
        .unwrap();
    let baseline_state = runtime.agent_state().await.unwrap();
    let baseline_active = baseline_state.active_workspace_entry.clone().unwrap();
    assert_eq!(baseline_active.workspace_id, ws_a.workspace_id);
    assert_eq!(baseline_active.usage_intent(), WorkspaceUsageIntent::Read);

    // 1. SwitchWorkspace rejects `access_mode: "exclusive_write"` before mutation.
    let err = switch_workspace::execute(
        &runtime,
        &agent_id,
        &AuthorityClass::OperatorInstruction,
        &json!({
            "workspace_id": ws_b.workspace_id,
            "access_mode": "exclusive_write"
        }),
    )
    .await
    .expect_err("SwitchWorkspace must reject exclusive_write");
    let msg = format!("{err:#}");
    assert!(
        msg.contains("exclusive write locking is no longer supported")
            && msg.contains("CreateWorktree"),
        "missing upgrade guidance: {msg}"
    );
    assert_eq!(
        runtime.agent_state().await.unwrap().active_workspace_entry,
        Some(baseline_active.clone()),
        "rejected exclusive_write must cause zero state mutation"
    );

    // 2. SwitchWorkspace rejects `exclusive: true` before mutation.
    let err = switch_workspace::execute(
        &runtime,
        &agent_id,
        &AuthorityClass::OperatorInstruction,
        &json!({
            "workspace_id": ws_b.workspace_id,
            "intent": "write",
            "exclusive": true
        }),
    )
    .await
    .expect_err("SwitchWorkspace must reject exclusive: true");
    assert!(format!("{err:#}").contains("exclusive write locking is no longer supported"));
    assert_eq!(
        runtime.agent_state().await.unwrap().active_workspace_entry,
        Some(baseline_active.clone()),
        "rejected exclusive=true must cause zero state mutation"
    );

    // 3. SwitchWorkspace rejects conflicting `intent: "write"` + `access_mode: "shared_read"`.
    let err = switch_workspace::execute(
        &runtime,
        &agent_id,
        &AuthorityClass::OperatorInstruction,
        &json!({
            "workspace_id": ws_b.workspace_id,
            "intent": "write",
            "access_mode": "shared_read"
        }),
    )
    .await
    .expect_err("conflicting intent and legacy access_mode must fail before mutation");
    let conflict_msg = format!("{err:#}");
    assert!(
        conflict_msg.contains("cannot combine") && conflict_msg.contains("shared_read"),
        "unexpected conflict message: {conflict_msg}"
    );
    assert_eq!(
        runtime.agent_state().await.unwrap().active_workspace_entry,
        Some(baseline_active.clone())
    );

    // 4. SwitchWorkspace preserves legacy `access_mode: "shared_read"` as read-only.
    let read_res = switch_workspace::execute(
        &runtime,
        &agent_id,
        &AuthorityClass::OperatorInstruction,
        &json!({
            "workspace_id": ws_b.workspace_id,
            "access_mode": "shared_read"
        }),
    )
    .await
    .expect("legacy shared_read must remain accepted as read-only");
    let read_json = read_res.envelope.result.as_ref().unwrap();
    assert_eq!(read_json["intent"], "read");
    assert_eq!(read_json["exclusive"], false);
    assert_eq!(read_json["effective_access"], "read_only");
    assert_eq!(read_json["access_mode"], "shared_read");

    let state_on_b = runtime
        .agent_state()
        .await
        .unwrap()
        .active_workspace_entry
        .clone()
        .unwrap();
    assert_eq!(state_on_b.workspace_id, ws_b.workspace_id);

    // 5. Legacy UseWorkspace rejects `mode: "isolated"` without explicit
    //    `exclusive: false`, before creating any worktree or mutating state.
    let roots_before = host
        .runtime_db()
        .execution_root_entries()
        .latest_all()
        .unwrap()
        .len();
    let err = use_workspace::execute(
        &runtime,
        &agent_id,
        &AuthorityClass::OperatorInstruction,
        &json!({
            "workspace_id": ws_a.workspace_id,
            "mode": "isolated"
        }),
    )
    .await
    .expect_err("UseWorkspace mode=isolated without exclusive=false must reject");
    let msg = format!("{err:#}");
    assert!(
        msg.contains("exclusive: false") && msg.contains("CreateWorktree"),
        "missing negotiation guidance: {msg}"
    );
    assert_eq!(
        host.runtime_db()
            .execution_root_entries()
            .latest_all()
            .unwrap()
            .len(),
        roots_before,
        "rejected UseWorkspace mode=isolated must not create a worktree"
    );
    assert_eq!(
        runtime.agent_state().await.unwrap().active_workspace_entry,
        Some(state_on_b.clone()),
        "rejected UseWorkspace mode=isolated must not mutate active state"
    );

    // 6. Legacy UseWorkspace rejects explicit `exclusive: true` and `access_mode: "exclusive_write"`.
    for bad_input in [
        json!({ "workspace_id": ws_a.workspace_id, "mode": "direct", "exclusive": true }),
        json!({ "workspace_id": ws_a.workspace_id, "mode": "direct", "access_mode": "exclusive_write" }),
    ] {
        let err = use_workspace::execute(
            &runtime,
            &agent_id,
            &AuthorityClass::OperatorInstruction,
            &bad_input,
        )
        .await
        .expect_err("UseWorkspace must reject exclusive requests");
        assert!(format!("{err:#}").contains("exclusive write locking is no longer supported"));
        assert_eq!(
            runtime.agent_state().await.unwrap().active_workspace_entry,
            Some(state_on_b.clone())
        );
    }

    // 7. Legacy UseWorkspace succeeds with `mode: "isolated"` + `exclusive: false`
    //    and never emits legacy `exclusive_write` in its JSON response.
    let iso_res = use_workspace::execute(
        &runtime,
        &agent_id,
        &AuthorityClass::OperatorInstruction,
        &json!({
            "workspace_id": ws_a.workspace_id,
            "mode": "isolated",
            "exclusive": false
        }),
    )
    .await
    .expect("UseWorkspace mode=isolated with exclusive=false should succeed");
    let iso_json = iso_res.envelope.result.as_ref().unwrap();
    let iso_serialized = serde_json::to_string(iso_json).unwrap();
    assert!(
        !iso_serialized.contains("exclusive_write"),
        "UseWorkspace response must never emit exclusive_write: {iso_serialized}"
    );
    assert_eq!(iso_json["intent"], "write");
    assert_eq!(iso_json["exclusive"], false);
    assert_eq!(iso_json["effective_access"], "read_write");

    // 8. Legacy UseWorkspace direct read-only stays read-only.
    let direct_read = use_workspace::execute(
        &runtime,
        &agent_id,
        &AuthorityClass::OperatorInstruction,
        &json!({
            "workspace_id": ws_b.workspace_id,
            "mode": "direct",
            "access_mode": "shared_read"
        }),
    )
    .await
    .expect("UseWorkspace direct shared_read should remain read-only");
    let direct_json = direct_read.envelope.result.as_ref().unwrap();
    assert_eq!(direct_json["intent"], "read");
    assert_eq!(direct_json["exclusive"], false);
    assert_eq!(direct_json["effective_access"], "read_only");

    assert!(
        snapshot_workspace_occupancies(host.runtime_db()).is_empty(),
        "no workspace_occupancies rows may be written during tool calls"
    );
    host.shutdown().await.unwrap();
}
