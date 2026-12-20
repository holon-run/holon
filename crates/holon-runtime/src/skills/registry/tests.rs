use super::*;
use std::{fs, path::PathBuf};
use tempfile::TempDir;

fn registration(root_path: PathBuf, source_kind: SkillRootSourceKind) -> SkillRootRegistration {
    SkillRootRegistration {
        source_kind,
        owner_agent_id: None,
        root_path,
        standalone_workspace_skills: false,
        scan_status: SkillRootScanStatus::NeverScanned,
        watch_status: SkillRootWatchStatus::NotWatched,
    }
}

fn write_skill(root: &Path, dirname: &str, name: &str, description: &str) {
    let skill_dir = root.join(dirname);
    fs::create_dir_all(&skill_dir).unwrap();
    fs::write(
        skill_dir.join("SKILL.md"),
        format!("---\nname: {name}\ndescription: {description}\n---\n\nBody\n"),
    )
    .unwrap();
}

#[test]
fn test_registry_new() {
    let registry = SkillsRegistry::new();
    assert!(registry.catalog().is_empty());
    assert!(registry.roots().is_empty());
}

#[test]
fn test_register_nonexistent_root() {
    let mut registry = SkillsRegistry::new();
    let result = registry.register_root(registration(
        PathBuf::from("/nonexistent"),
        SkillRootSourceKind::UserGlobal,
    ));
    assert!(result.is_ok());
    assert!(registry.catalog().is_empty());
    assert!(registry.roots().is_empty());
}

#[test]
fn test_catalog_precedence() {
    let mut registry = SkillsRegistry::new();

    Arc::make_mut(&mut registry.entries).push(SkillCatalogEntry {
        skill_id: "user_skill".to_string(),
        root_id: "user_global:test-root".to_string(),
        skill_dir: "test".to_string(),
        name: "test".to_string(),
        description: "user".to_string(),
        path: PathBuf::from("/user/test"),
        scope: SkillScope::UserGlobal,
    });

    Arc::make_mut(&mut registry.entries).push(SkillCatalogEntry {
        skill_id: "agent_skill".to_string(),
        root_id: "agent_home:test-root".to_string(),
        skill_dir: "test".to_string(),
        name: "test".to_string(),
        description: "agent".to_string(),
        path: PathBuf::from("/agent/test"),
        scope: SkillScope::Agent,
    });

    Arc::make_mut(&mut registry.entries).push(SkillCatalogEntry {
        skill_id: "workspace_skill".to_string(),
        root_id: "workspace:test-root".to_string(),
        skill_dir: "test".to_string(),
        name: "test".to_string(),
        description: "workspace".to_string(),
        path: PathBuf::from("/workspace/test"),
        scope: SkillScope::Workspace,
    });

    let catalog = registry.catalog();
    assert_eq!(catalog.len(), 1);
    assert_eq!(catalog[0].scope, SkillScope::Workspace);
    assert_eq!(catalog[0].description, "workspace");
}

#[test]
fn test_catalog_with_filter() {
    let mut registry = SkillsRegistry::new();

    Arc::make_mut(&mut registry.entries).push(SkillCatalogEntry {
        skill_id: "skill1".to_string(),
        root_id: "agent_home:test-root".to_string(),
        skill_dir: "skill_a".to_string(),
        name: "skill_a".to_string(),
        description: "agent".to_string(),
        path: PathBuf::from("/a"),
        scope: SkillScope::Agent,
    });

    Arc::make_mut(&mut registry.entries).push(SkillCatalogEntry {
        skill_id: "skill2".to_string(),
        root_id: "user_global:test-root".to_string(),
        skill_dir: "skill_b".to_string(),
        name: "skill_b".to_string(),
        description: "user".to_string(),
        path: PathBuf::from("/b"),
        scope: SkillScope::UserGlobal,
    });

    let agent_catalog = registry.catalog_with_filter(Some(SkillScope::Agent));
    assert_eq!(agent_catalog.len(), 1);
    assert_eq!(agent_catalog[0].scope, SkillScope::Agent);
}

#[test]
fn refresh_root_replaces_snapshot_for_create_update_and_delete() {
    let temp = TempDir::new().unwrap();
    let root = temp.path().join("skills");
    fs::create_dir_all(&root).unwrap();
    write_skill(&root, "demo", "demo", "first");

    let mut registry = SkillsRegistry::new();
    registry
        .register_root(registration(root.clone(), SkillRootSourceKind::UserGlobal))
        .unwrap();
    assert_eq!(registry.catalog()[0].description, "first");

    write_skill(&root, "demo", "demo", "updated");
    assert!(registry.refresh_root(&root).unwrap());
    assert_eq!(registry.catalog()[0].description, "updated");

    fs::remove_dir_all(root.join("demo")).unwrap();
    assert!(registry.refresh_root(&root).unwrap());
    assert!(registry.catalog().is_empty());
    assert!(matches!(
        registry.roots()[0].scan_status,
        SkillRootScanStatus::Scanned { .. }
    ));
}

#[test]
fn register_root_skips_unchanged_root_and_refreshes_changed_input() {
    let temp = TempDir::new().unwrap();
    let root = temp.path().join("skills");
    fs::create_dir_all(&root).unwrap();
    write_skill(&root, "first", "first", "first");

    let registration = registration(root.clone(), SkillRootSourceKind::UserGlobal);
    let mut registry = SkillsRegistry::new();
    registry.register_root(registration.clone()).unwrap();
    Arc::make_mut(&mut registry.entries)[0].description = "cached".to_string();

    registry
        .sync_effective_roots([registration.clone()])
        .unwrap();
    assert_eq!(registry.catalog()[0].description, "cached");

    write_skill(&root, "second", "second", "second");
    registry.sync_effective_roots([registration]).unwrap();
    assert_eq!(registry.catalog().len(), 2);
}

#[test]
fn rescan_rebuilds_all_registered_root_snapshots() {
    let temp = TempDir::new().unwrap();
    let user_root = temp.path().join("user");
    let agent_root = temp.path().join("agent");
    fs::create_dir_all(&user_root).unwrap();
    fs::create_dir_all(&agent_root).unwrap();
    write_skill(&user_root, "same", "same", "user");
    write_skill(&agent_root, "same", "same", "agent");

    let mut registry = SkillsRegistry::new();
    registry
        .register_root(registration(
            user_root.clone(),
            SkillRootSourceKind::UserGlobal,
        ))
        .unwrap();
    registry
        .register_root(registration(
            agent_root.clone(),
            SkillRootSourceKind::AgentHome,
        ))
        .unwrap();
    assert_eq!(registry.catalog()[0].description, "agent");

    fs::remove_dir_all(agent_root.join("same")).unwrap();
    registry.rescan();
    assert_eq!(registry.catalog()[0].description, "user");
}

#[test]
fn replace_roots_removes_stale_root_entries() {
    let temp = TempDir::new().unwrap();
    let first_root = temp.path().join("first");
    let second_root = temp.path().join("second");
    fs::create_dir_all(&first_root).unwrap();
    fs::create_dir_all(&second_root).unwrap();
    write_skill(&first_root, "first", "first", "old");
    write_skill(&second_root, "second", "second", "new");

    let mut registry = SkillsRegistry::new();
    registry
        .replace_roots(vec![registration(
            first_root.clone(),
            SkillRootSourceKind::Workspace,
        )])
        .unwrap();
    assert_eq!(registry.catalog()[0].name, "first");

    registry
        .replace_roots(vec![registration(
            second_root.clone(),
            SkillRootSourceKind::Workspace,
        )])
        .unwrap();
    let catalog = registry.catalog();
    assert_eq!(catalog.len(), 1);
    assert_eq!(catalog[0].name, "second");
    assert_eq!(registry.roots().len(), 1);
    assert_eq!(registry.roots()[0].root_path, second_root);
}

#[test]
fn catalog_for_roots_selects_without_clearing_shared_registry() {
    let temp = TempDir::new().unwrap();
    let first_root = temp.path().join("first");
    let second_root = temp.path().join("second");
    fs::create_dir_all(&first_root).unwrap();
    fs::create_dir_all(&second_root).unwrap();
    write_skill(&first_root, "first", "first", "one");
    write_skill(&second_root, "second", "second", "two");

    let first_registration = registration(first_root.clone(), SkillRootSourceKind::Workspace);
    let second_registration = registration(second_root.clone(), SkillRootSourceKind::Workspace);

    let mut registry = SkillsRegistry::new();
    registry
        .sync_effective_roots(vec![first_registration.clone(), second_registration])
        .unwrap();

    let first_catalog = registry.catalog_for_roots(&[first_registration], None);
    assert_eq!(first_catalog.len(), 1);
    assert_eq!(first_catalog[0].name, "first");
    assert_eq!(registry.catalog().len(), 2);
}

#[test]
fn sync_duplicate_effective_path_keeps_the_last_registration() {
    let temp = TempDir::new().unwrap();
    let root = temp.path().join("skills");
    write_skill(&root, "demo", "demo", "original");
    let agent = registration(root.clone(), SkillRootSourceKind::AgentHome);
    let workspace = registration(root.clone(), SkillRootSourceKind::Workspace);
    let mut registry = SkillsRegistry::new();
    registry
        .sync_effective_roots([agent.clone(), workspace.clone()])
        .unwrap();
    assert_eq!(registry.catalog()[0].scope, SkillScope::Workspace);
    assert!(registry.record_watcher_started(&root));
    let before = registry.clone();
    registry.sync_effective_roots([agent, workspace]).unwrap();
    assert_eq!(registry, before);
}

#[test]
fn content_refresh_preserves_watching_and_failed_registration_status() {
    for failed in [false, true] {
        let temp = TempDir::new().unwrap();
        let root = temp.path().join("skills");
        write_skill(&root, "demo", "demo", "original");
        let registration = registration(root.clone(), SkillRootSourceKind::AgentHome);
        let mut registry = SkillsRegistry::new();
        registry.register_root(registration.clone()).unwrap();
        assert!(registry.record_watcher_started(&root));
        if failed {
            assert!(registry.record_watcher_failure(&root, "watch backend failed"));
        }
        let status = registry.roots()[0].watch_status.clone();
        write_skill(&root, "demo", "demo", "successfully refreshed content");
        registry.sync_effective_roots([registration]).unwrap();
        assert_eq!(
            registry.catalog()[0].description,
            "successfully refreshed content"
        );
        assert_eq!(registry.roots()[0].watch_status, status);
    }
}

#[test]
fn watcher_failure_is_recorded_without_changing_catalog() {
    let temp = TempDir::new().unwrap();
    let root = temp.path().join("skills");
    fs::create_dir_all(&root).unwrap();
    write_skill(&root, "demo", "demo", "available");

    let mut registry = SkillsRegistry::new();
    registry
        .register_root(registration(root.clone(), SkillRootSourceKind::UserGlobal))
        .unwrap();

    assert!(registry.record_watcher_started(&root));
    assert!(registry.record_watcher_failure(&root, "backend unavailable"));
    assert_eq!(registry.catalog()[0].description, "available");
    assert!(matches!(
        registry.roots()[0].watch_status,
        SkillRootWatchStatus::Failed { .. }
    ));
}
