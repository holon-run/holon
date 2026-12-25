use super::*;
use crate::config::AppConfig;
use crate::runtime_db::RuntimeDb;
use tempfile::tempdir;

fn test_sqlite_startup() -> (tempfile::TempDir, AppConfig, RuntimeDb) {
    let home = tempdir().unwrap();
    std::fs::write(
        home.path().join("config.json"),
        r#"{"model":{"default":"openai/gpt-5.4"}}"#,
    )
    .unwrap();
    let config = AppConfig::load_with_home(Some(home.path().to_path_buf())).unwrap();
    let runtime_db =
        RuntimeDb::open_and_migrate(config.runtime_db_path(), config.runtime_db_lock_path())
            .unwrap();
    (home, config, runtime_db)
}

fn test_registry() -> (tempfile::TempDir, RuntimeRegistry) {
    let (home, config, runtime_db) = test_sqlite_startup();
    let registry = RuntimeRegistry::new(config, runtime_db).unwrap();
    (home, registry)
}

#[test]
fn sqlite_only_startup_ignores_unreadable_legacy_files_and_fifos() {
    let (_home, config, db) = test_sqlite_startup();
    let default_legacy = config
        .agent_root_dir()
        .join(&config.default_agent_id)
        .join(".holon/state/agent.json");
    std::fs::create_dir_all(default_legacy.parent().unwrap()).unwrap();
    std::fs::write(&default_legacy, b"\xffunreadable legacy state").unwrap();

    #[cfg(unix)]
    let fifo_path = {
        let fifo = config
            .agent_root_dir()
            .join(&config.default_agent_id)
            .join(".holon/ledger/events.jsonl");
        std::fs::create_dir_all(fifo.parent().unwrap()).unwrap();
        let c_path = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0);
        fifo
    };

    RuntimeRegistry::new(config, db.clone()).unwrap();
    let storage_domains_exists: bool = db
            .connection()
            .unwrap()
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='storage_domains')",
                [],
                |row| row.get(0),
            )
            .unwrap();
    assert!(!storage_domains_exists);
    assert_eq!(
        std::fs::read(&default_legacy).unwrap(),
        b"\xffunreadable legacy state"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileTypeExt;
        assert!(std::fs::symlink_metadata(&fifo_path)
            .unwrap()
            .file_type()
            .is_fifo());
    }
}

#[test]
fn sqlite_only_startup_ignores_nondefault_legacy_files_and_preserves_sqlite_state() {
    let (_home, config, db) = test_sqlite_startup();
    let state = crate::types::AgentState::new("old-nondefault");
    db.agent_states().upsert_for_fixture(&state).unwrap();
    let path = config
        .agent_root_dir()
        .join(&state.id)
        .join(".holon/ledger/messages.jsonl");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, "unimported legacy messages").unwrap();
    RuntimeRegistry::new(config, db.clone()).unwrap();
    assert_eq!(db.agent_states().latest(&state.id).unwrap(), Some(state));
    assert_eq!(
        std::fs::read_to_string(path).unwrap(),
        "unimported legacy messages"
    );
}

#[test]
fn sqlite_only_startup_reopens_current_database_without_legacy_body_replay() {
    let (_home, config, db) = test_sqlite_startup();
    let state = crate::types::AgentState::new(&config.default_agent_id);
    db.agent_states().upsert_for_fixture(&state).unwrap();
    drop(RuntimeRegistry::new(config.clone(), db.clone()).unwrap());
    let path = config
        .agent_root_dir()
        .join(&state.id)
        .join(".holon/state/agent.json");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, b"\xffignored old state").unwrap();
    let reopened =
        RuntimeDb::open_and_migrate(config.runtime_db_path(), config.runtime_db_lock_path())
            .unwrap();
    RuntimeRegistry::new(config, reopened.clone()).unwrap();
    assert_eq!(
        reopened.agent_states().latest(&state.id).unwrap(),
        Some(state)
    );
    assert_eq!(std::fs::read(path).unwrap(), b"\xffignored old state");
}

#[test]
fn validate_agent_id_rejects_deleting_trash_suffix() {
    assert!(validate_agent_id_format("agent.deleting_trash").is_err());
    // Plain ids containing dots or the words without the suffix stay legal.
    assert!(validate_agent_id_format("deleting_trash").is_ok());
    assert!(validate_agent_id_format("a-b_c.d").is_ok());
    assert!(validate_agent_id_format("").is_err());
}

const ROOT_ID: &str = "canonical_root:ws_test";
const WS_ID: &str = "ws_test";

#[test]
fn workspace_occupancy_conflicts_only_between_exclusive_writers() -> Result<()> {
    use WorkspaceAccessMode::{ExclusiveWrite, SharedRead};

    let (_home, registry) = test_registry();
    for (root, held, requested, allowed) in [
        ("read-read", SharedRead, SharedRead, true),
        ("write-read", ExclusiveWrite, SharedRead, true),
        ("read-write", SharedRead, ExclusiveWrite, true),
        ("write-write", ExclusiveWrite, ExclusiveWrite, false),
    ] {
        let first = registry
            .acquire_workspace_occupancy(WS_ID, root, "agent-a", held)?
            .expect(root);
        let second = registry.acquire_workspace_occupancy(WS_ID, root, "agent-b", requested);
        if allowed {
            let other = second?.expect(root);
            assert_ne!(first.occupancy_id, other.occupancy_id, "{root}");
        } else {
            let err = second.unwrap_err();
            assert!(
                err.to_string()
                    .contains("already has an exclusive_write holder"),
                "{root}: {err}"
            );
        }
        let active = registry.active_workspace_occupancies_for_root(root)?;
        assert_eq!(active.len(), if allowed { 2 } else { 1 }, "{root}");
    }
    Ok(())
}

#[test]
fn same_agent_reacquires_the_same_occupancy_in_each_mode() -> Result<()> {
    let (_home, registry) = test_registry();
    for (root, mode) in [
        ("read", WorkspaceAccessMode::SharedRead),
        ("write", WorkspaceAccessMode::ExclusiveWrite),
    ] {
        let acquire = || registry.acquire_workspace_occupancy(WS_ID, root, "agent-a", mode);
        let first = acquire()?.expect(root);
        let again = acquire()?.expect(root);
        assert_eq!(again.occupancy_id, first.occupancy_id, "{mode:?}");
        assert_eq!(
            registry.active_workspace_occupancies_for_root(root)?.len(),
            1,
            "{mode:?}"
        );
    }
    Ok(())
}

#[test]
fn cleanup_lease_blocks_new_occupancy_until_released() {
    let (_home, registry) = test_registry();

    let lease = registry.acquire_workspace_cleanup_lease(ROOT_ID).unwrap();
    let error = registry
        .acquire_workspace_occupancy(
            WS_ID,
            ROOT_ID,
            "agent-a",
            WorkspaceAccessMode::ExclusiveWrite,
        )
        .unwrap_err();
    assert!(error.to_string().contains("is being removed"));

    drop(lease);
    assert!(registry
        .acquire_workspace_occupancy(
            WS_ID,
            ROOT_ID,
            "agent-a",
            WorkspaceAccessMode::ExclusiveWrite,
        )
        .unwrap()
        .is_some());
}

#[test]
fn cleanup_lease_rejects_any_active_occupancy() {
    let (_home, registry) = test_registry();

    registry
        .acquire_workspace_occupancy(WS_ID, ROOT_ID, "agent-a", WorkspaceAccessMode::SharedRead)
        .unwrap();

    let error = registry
        .acquire_workspace_cleanup_lease(ROOT_ID)
        .err()
        .expect("active occupancy should block cleanup lease");
    assert!(error.to_string().contains("still has active occupancy"));
}

#[test]
fn task_worktree_handoff_requires_the_exact_occupancy_and_reserves_the_root() {
    let (_home, registry) = test_registry();
    let original = registry
        .acquire_workspace_occupancy(WS_ID, ROOT_ID, "child", WorkspaceAccessMode::ExclusiveWrite)
        .unwrap()
        .unwrap();
    let mut stale = original.clone();
    stale.occupancy_id = "different-occupancy".to_owned();
    assert!(registry
        .reserve_workspace_cleanup_lease(ROOT_ID, Some(&stale), || {
            panic!("a stale snapshot must not reach the handoff")
        })
        .is_err());
    assert!(registry
        .reserve_workspace_cleanup_lease(ROOT_ID, Some(&original), || {
            anyhow::bail!("durable handoff rejected")
        })
        .is_err());
    let lease = registry
        .reserve_workspace_cleanup_lease(ROOT_ID, Some(&original), || {
            registry.release_workspace_occupancy(&original.occupancy_id)?;
            Ok(())
        })
        .unwrap();
    assert!(registry
        .acquire_workspace_occupancy(WS_ID, ROOT_ID, "other", WorkspaceAccessMode::SharedRead)
        .is_err());
    drop(lease);
    assert!(registry
        .acquire_workspace_occupancy(WS_ID, ROOT_ID, "other", WorkspaceAccessMode::SharedRead)
        .is_ok());
}

#[test]
fn release_marks_occupancy_once_and_removes_it_from_active_list() -> Result<()> {
    let (_home, registry) = test_registry();
    let record = registry
        .acquire_workspace_occupancy(WS_ID, ROOT_ID, "agent-a", WorkspaceAccessMode::SharedRead)?
        .expect("acquired");
    let release = || registry.release_workspace_occupancy(&record.occupancy_id);
    let first = release()?.expect("first release");
    assert!(first.released_at.is_some());
    assert!(registry
        .active_workspace_occupancies_for_root(ROOT_ID)?
        .is_empty());
    let again = release()?.expect("repeat release");
    assert_eq!(again.occupancy_id, first.occupancy_id);
    assert_eq!(again.released_at, first.released_at);
    Ok(())
}

#[test]
fn release_nonexistent_id_returns_none() {
    let (_home, registry) = test_registry();
    let result = registry
        .release_workspace_occupancy("occ_nonexistent")
        .unwrap();
    assert!(result.is_none());
}

// ── active_workspace_occupancies_for_root ──

#[test]
fn active_occupancies_filter_excludes_released() {
    let (_home, registry) = test_registry();

    let r1 = registry
        .acquire_workspace_occupancy(WS_ID, ROOT_ID, "agent-a", WorkspaceAccessMode::SharedRead)
        .unwrap()
        .unwrap();
    let _r2 = registry
        .acquire_workspace_occupancy(WS_ID, ROOT_ID, "agent-b", WorkspaceAccessMode::SharedRead)
        .unwrap()
        .unwrap();

    // Release one.
    registry
        .release_workspace_occupancy(&r1.occupancy_id)
        .unwrap();

    let active = registry
        .active_workspace_occupancies_for_root(ROOT_ID)
        .unwrap();
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].holder_agent_id, "agent-b");
}

#[test]
fn active_occupancies_filter_by_root_id() {
    let (_home, registry) = test_registry();

    registry
        .acquire_workspace_occupancy(
            WS_ID,
            "canonical_root:ws_a",
            "agent-a",
            WorkspaceAccessMode::SharedRead,
        )
        .unwrap();
    registry
        .acquire_workspace_occupancy(
            WS_ID,
            "canonical_root:ws_b",
            "agent-b",
            WorkspaceAccessMode::SharedRead,
        )
        .unwrap();

    let active_a = registry
        .active_workspace_occupancies_for_root("canonical_root:ws_a")
        .unwrap();
    assert_eq!(active_a.len(), 1);
    assert_eq!(active_a[0].holder_agent_id, "agent-a");
}

// ── ensure_workspace_entry ──

#[test]
fn ensure_workspace_entry_reuses_the_deterministic_id() -> Result<()> {
    let (_home, registry) = test_registry();
    let dir = tempdir()?;
    let first = registry.ensure_workspace_entry(dir.path().to_path_buf())?;
    let again = registry.ensure_workspace_entry(dir.path().to_path_buf())?;
    assert_eq!(
        first.workspace_id,
        ids::deterministic_workspace_id(dir.path())
    );
    assert_eq!(again.workspace_id, first.workspace_id);
    Ok(())
}

#[test]
fn ensure_workspace_entry_rejects_legacy_random_id_without_migrating() {
    use holon_client::wire::WorkspaceRepairStatus;

    let (_home, registry) = test_registry();
    let dir = tempdir().unwrap();
    let anchor = dir.path().join("repo with 'quote");
    let legacy = WorkspaceEntry::new(
        "legacy-random-workspace-id",
        anchor.clone(),
        Some("legacy-workspace".into()),
    );
    registry
        .inner
        .host_storage
        .append_workspace_entry(&legacy)
        .unwrap();

    let error = registry.ensure_workspace_entry(anchor.clone()).unwrap_err();
    let expected_id = ids::deterministic_workspace_id(&anchor);
    assert!(
        error
            .to_string()
            .contains("unsupported legacy workspace ID"),
        "unexpected error: {error:#}"
    );
    assert!(
        error.to_string().contains(&expected_id),
        "error should identify the expected deterministic ID: {error:#}"
    );

    assert!(error.to_string().contains(&format!(
        "holon workspace repair '{}/repo with '\\''quote'",
        dir.path().display()
    )));
    assert_eq!(registry.workspace_entries().unwrap(), vec![legacy.clone()]);

    let config = registry.config();
    let db = registry.inner.host_storage.runtime_db().unwrap().unwrap();
    let repair = || {
        crate::runtime_db::workspace_repair::repair_workspace(
            &db,
            &config.data_dir,
            &config.default_agent_id,
            &anchor,
        )
        .unwrap()
    };
    let repaired = repair();
    assert_eq!(repaired.status, WorkspaceRepairStatus::Repaired);
    assert_eq!(repaired.changed_rows, 1);
    assert_eq!(
        repaired.old_workspace_id.as_deref(),
        Some(legacy.workspace_id.as_str())
    );
    assert_eq!(repaired.expected_workspace_id, expected_id);
    let current = WorkspaceEntry {
        workspace_id: expected_id,
        ..legacy
    };
    assert_eq!(registry.workspace_entries().unwrap(), vec![current.clone()]);
    let agent_rows: u32 = db
        .connection()
        .unwrap()
        .query_row("SELECT COUNT(*) FROM agent_states", [], |row| row.get(0))
        .unwrap();
    assert_eq!(
        agent_rows, 0,
        "repair must not bind or select an agent workspace"
    );

    let unchanged = repair();
    assert_eq!(unchanged.status, WorkspaceRepairStatus::Unchanged);
    assert_eq!(unchanged.changed_rows, 0);
    assert_eq!(registry.ensure_workspace_entry(anchor).unwrap(), current);
}

#[test]
fn ensure_workspace_entry_extracts_repo_name() {
    let (_home, registry) = test_registry();
    let dir = tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("my-repo-name")).unwrap();
    let repo_path = dir.path().join("my-repo-name");

    let entry = registry.ensure_workspace_entry(repo_path).unwrap();
    assert_eq!(entry.repo_name.as_deref(), Some("my-repo-name"));
}

#[test]
fn ensure_workspace_entry_recognizes_agent_home_path() {
    let (_home, registry) = test_registry();
    let identity = registry.ensure_default_agent_identity().unwrap();
    let projection = registry
        .inner
        .host_storage
        .runtime_db()
        .unwrap()
        .unwrap()
        .agent_canonical_relations()
        .latest(&identity.agent_id)
        .unwrap()
        .unwrap();
    assert_eq!(
        projection.sources.durability,
        Some(crate::types::AgentCanonicalValueSource::Canonical)
    );
    assert_eq!(
        projection.sources.lifecycle_attachment,
        Some(crate::types::AgentCanonicalValueSource::Canonical)
    );
    assert_eq!(
        projection.sources.capability_policy,
        Some(crate::types::AgentCanonicalValueSource::Canonical)
    );
    assert_eq!(
        projection.sources.message_policy,
        Some(crate::types::AgentCanonicalValueSource::Canonical)
    );
    let agent_id = registry.config().default_agent_id.clone();
    let agent_home = registry.config().agent_root_dir().join(&agent_id);
    std::fs::create_dir_all(&agent_home).unwrap();

    let entry = registry.ensure_workspace_entry(agent_home.clone()).unwrap();

    assert_eq!(entry.workspace_id, agent_home_workspace_id(&agent_id));
    assert_eq!(entry.workspace_alias.as_deref(), Some("agent_home"));
    assert_eq!(entry.workspace_kind.as_deref(), Some("agent_home"));
    assert_eq!(entry.owner_agent_id.as_deref(), Some(agent_id.as_str()));
    assert_eq!(
        entry.workspace_id,
        registry
            .ensure_workspace_entry(agent_home)
            .unwrap()
            .workspace_id
    );
}

#[test]
fn real_checkout_fence_serializes_aliases_without_excluding_ordinary_users() -> Result<()> {
    let (_home, registry) = test_registry();
    let dir = tempdir()?;
    let real_wt = dir.path().canonicalize()?.join("real-worktree");
    let nested_cwd = real_wt.join("subdir");
    std::fs::create_dir_all(&nested_cwd)?;
    let alias_wt = dir.path().canonicalize()?.join("alias-worktree");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&real_wt, &alias_wt)?;
    #[cfg(not(unix))]
    let alias_wt = real_wt.clone();

    let real_target = CheckoutFenceTarget::from_root_id_and_path("root-real", &real_wt);
    let alias_target = CheckoutFenceTarget::from_root_id_and_path("root-alias", &alias_wt);
    let nested_alias_target =
        CheckoutFenceTarget::from_root_id_and_path("root-alias-sub", alias_wt.join("subdir"));

    // 1. Ordinary users do NOT exclude each other (even on the same real checkout/alias).
    let g1 = registry.enter_checkout_admission(&real_target)?;
    let g2 = registry.enter_checkout_admission(&alias_target)?;
    let g3 = registry.enter_checkout_admission(&nested_alias_target)?;

    // 2. While any admission holds the checkout (even via nested symlink alias),
    //    destructive cleanup MUST refuse.
    drop(g1);
    drop(g2);
    let err = registry
        .reserve_real_reference_cleanup_lease(&real_target, |_| Ok(()))
        .err()
        .expect("nested alias admission must block cleanup");
    assert!(err.to_string().contains("active admission"));
    drop(g3);

    // 3. Stale/bare `workspace_occupancies` row must NOT block
    //    `reserve_real_reference_cleanup_lease`.
    registry.acquire_workspace_occupancy(
        WS_ID,
        "root-real",
        "stale-agent",
        WorkspaceAccessMode::ExclusiveWrite,
    )?;

    // 4. Failed handoff rolls back the cleanup lease cleanly (no stuck lock).
    assert!(registry
        .reserve_real_reference_cleanup_lease(&real_target, |_| anyhow::bail!("handoff failed"))
        .is_err());
    assert!(!registry.has_active_cleanup_lease(&real_target));

    // 5. Active cleanup lease blocks admission, execution, and occupancy via
    //    root ID, symlink alias, and nested alias cwd.
    let lease = registry.reserve_real_reference_cleanup_lease(&real_target, |_| Ok(()))?;
    assert!(registry.has_active_cleanup_lease(&alias_target));
    assert!(registry.enter_checkout_admission(&real_target).is_err());
    assert!(registry.enter_checkout_admission(&alias_target).is_err());
    assert!(registry
        .enter_checkout_admission(&nested_alias_target)
        .is_err());
    assert!(registry
        .admit_checkout_execution(
            &alias_target,
            WorkspaceExecutionObservation {
                execution_id: "exec-blocked".into(),
                holder_agent_id: "agent-a".into(),
                holder_incarnation: Some(1),
                workspace_id: Some(WS_ID.into()),
                execution_root_id: Some("root-alias".into()),
                root_generation: None,
                execution_root_path: Some(alias_wt.clone()),
                intent: Some(crate::system::WorkspaceUsageIntent::Write),
                state: WorkspaceExecutionState::Running,
            },
        )
        .is_err());
    drop(lease);
    assert!(!registry.has_active_cleanup_lease(&real_target));

    // 6. Live execution guard transitions and ExitUnknown persistence across drop.
    let exec_guard = registry.admit_checkout_execution(
        &alias_target,
        WorkspaceExecutionObservation {
            execution_id: "exec-unknown".into(),
            holder_agent_id: "agent-a".into(),
            holder_incarnation: Some(1),
            workspace_id: Some(WS_ID.into()),
            execution_root_id: Some("root-real".into()),
            root_generation: None,
            execution_root_path: Some(alias_wt),
            intent: Some(crate::system::WorkspaceUsageIntent::Write),
            state: WorkspaceExecutionState::Running,
        },
    )?;
    exec_guard.set_state(WorkspaceExecutionState::Cancelling);
    assert_eq!(registry.live_execution_observations().len(), 1);
    assert_eq!(
        registry.live_execution_observations()[0].state,
        WorkspaceExecutionState::Cancelling
    );
    exec_guard.set_state(WorkspaceExecutionState::ExitUnknown);
    drop(exec_guard);
    assert_eq!(
        registry.live_execution_observations().len(),
        1,
        "ExitUnknown must persist after guard drop until explicitly confirmed"
    );
    registry.clear_live_execution_observation("exec-unknown");
    assert!(registry.live_execution_observations().is_empty());
    Ok(())
}
