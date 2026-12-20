use tempfile::tempdir;

use super::*;

fn assert_workspace_duplicate(loaded: &LoadedAgentsMd, agent_path: &Path) {
    assert_eq!(loaded.agent_status, AgentsMdLoadStatus::Loaded);
    assert_eq!(loaded.agent_source.as_ref().unwrap().path, agent_path);
    assert!(loaded.workspace_source.is_none());
    assert_eq!(
        loaded.workspace_status,
        AgentsMdLoadStatus::DuplicateOfAgentScope
    );
    let view = crate::types::LoadedAgentsMdView::from(loaded);
    assert!(view.workspace_source.is_none());
    assert_eq!(view.workspace_status, loaded.workspace_status);
}

#[test]
fn agent_home_workspace_omits_duplicate_without_claude_fallback() {
    let home = tempdir().unwrap();
    let agent_path = home.path().join(AGENTS_MD_FILENAME);
    std::fs::write(&agent_path, "agent guidance").unwrap();
    // Deduplication must not reopen fallback selection, even if it would fail.
    std::fs::create_dir(home.path().join(CLAUDE_MD_FILENAME)).unwrap();

    let loaded = load_agents_md(None, home.path(), Some(home.path())).unwrap();

    assert_workspace_duplicate(&loaded, &agent_path);
    assert_eq!(loaded.agent_source.unwrap().content, "agent guidance");
}

#[test]
fn independent_files_with_equal_text_keep_both_scopes() {
    let agent = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    for root in [agent.path(), workspace.path()] {
        std::fs::write(root.join(AGENTS_MD_FILENAME), "identical guidance").unwrap();
    }
    let loaded = load_agents_md(None, agent.path(), Some(workspace.path())).unwrap();

    assert!(loaded.agent_source.is_some());
    assert!(loaded.workspace_source.is_some());
    assert_eq!(loaded.workspace_status, AgentsMdLoadStatus::Loaded);
}

#[test]
fn missing_agent_in_shared_root_preserves_workspace_fallback_and_missing_states() {
    let home = tempdir().unwrap();
    let missing = load_agents_md(None, home.path(), Some(home.path())).unwrap();
    assert_eq!(missing.agent_status, AgentsMdLoadStatus::NotFound);
    assert_eq!(missing.workspace_status, AgentsMdLoadStatus::NotFound);

    std::fs::write(home.path().join(CLAUDE_MD_FILENAME), "fallback guidance").unwrap();
    let loaded = load_agents_md(None, home.path(), Some(home.path())).unwrap();
    assert!(loaded.agent_source.is_none());
    assert_eq!(loaded.agent_status, AgentsMdLoadStatus::NotFound);
    assert_eq!(loaded.workspace_status, AgentsMdLoadStatus::Loaded);
    assert_eq!(
        loaded.workspace_source.unwrap().kind,
        AgentsMdKind::ClaudeMdFallback
    );
}

#[cfg(unix)]
#[test]
fn symlink_aliases_and_selected_claude_fallback_omit_duplicate() {
    use std::os::unix::fs::symlink;

    let dir = tempdir().unwrap();
    let agent = dir.path().join("agent");
    std::fs::create_dir(&agent).unwrap();
    let agent_path = agent.join(AGENTS_MD_FILENAME);
    std::fs::write(&agent_path, "agent guidance").unwrap();
    let alias = dir.path().join("alias");
    symlink(&agent, &alias).unwrap();
    let loaded = load_agents_md(None, &agent, Some(&alias)).unwrap();
    assert_workspace_duplicate(&loaded, &agent_path);
    // Keep the original agent display path, not its canonical replacement.
    let loaded = load_agents_md(None, &alias, Some(&agent)).unwrap();
    assert_workspace_duplicate(&loaded, &alias.join(AGENTS_MD_FILENAME));

    for filename in [AGENTS_MD_FILENAME, CLAUDE_MD_FILENAME] {
        let workspace = tempdir().unwrap();
        symlink(&agent_path, workspace.path().join(filename)).unwrap();
        let loaded = load_agents_md(None, &agent, Some(workspace.path())).unwrap();
        assert_workspace_duplicate(&loaded, &agent_path);
    }
}

#[cfg(unix)]
#[test]
fn unix_hard_link_omits_duplicate() {
    let agent = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let agent_path = agent.path().join(AGENTS_MD_FILENAME);
    let workspace_path = workspace.path().join(AGENTS_MD_FILENAME);
    std::fs::write(&agent_path, "agent guidance").unwrap();
    std::fs::hard_link(&agent_path, &workspace_path).unwrap();
    assert_ne!(
        std::fs::canonicalize(&agent_path).unwrap(),
        std::fs::canonicalize(&workspace_path).unwrap()
    );

    let loaded = load_agents_md(None, agent.path(), Some(workspace.path())).unwrap();
    assert_workspace_duplicate(&loaded, &agent_path);
}

#[cfg(unix)]
#[test]
fn user_global_alias_is_not_deduplicated() {
    let user = tempdir().unwrap();
    let agent = tempdir().unwrap();
    std::fs::create_dir(user.path().join(".agents")).unwrap();
    let agent_path = agent.path().join(AGENTS_MD_FILENAME);
    std::fs::write(&agent_path, "agent guidance").unwrap();
    std::os::unix::fs::symlink(
        &agent_path,
        user.path().join(".agents").join(AGENTS_MD_FILENAME),
    )
    .unwrap();

    let loaded = load_agents_md(Some(user.path()), agent.path(), Some(agent.path())).unwrap();
    assert_workspace_duplicate(&loaded, &agent_path);
    assert!(loaded.user_global_source.is_some());
    assert_eq!(loaded.user_global_status, AgentsMdLoadStatus::Loaded);
}

#[test]
fn identity_probe_failure_and_differing_reads_do_not_deduplicate() {
    let home = tempdir().unwrap();
    let path = home.path().join(AGENTS_MD_FILENAME);
    std::fs::write(&path, "first version").unwrap();
    let (agent, _) = load_agent_agents_md(home.path()).unwrap();
    let agent = agent.unwrap();
    std::fs::write(&path, "second version").unwrap();
    let (workspace, _) = load_workspace_agents_md(Some(home.path())).unwrap();
    let workspace = workspace.unwrap();
    assert!(same_instruction_file(&agent.path, &workspace.path));
    assert!(!duplicates_agent_source(&agent, &workspace));

    let mut workspace = workspace;
    workspace.content = agent.content.clone();
    std::fs::remove_file(&path).unwrap();
    assert!(!duplicates_agent_source(&agent, &workspace));
}

#[test]
fn same_root_read_errors_keep_scope_and_path() {
    for invalid_utf8 in [false, true] {
        let home = tempdir().unwrap();
        let path = home.path().join(AGENTS_MD_FILENAME);
        if invalid_utf8 {
            std::fs::write(&path, [0xff]).unwrap();
        } else {
            std::fs::create_dir(&path).unwrap();
        }
        let error = load_agents_md(None, home.path(), Some(home.path())).unwrap_err();
        let message = format!("{error:#}");
        assert!(message.contains("failed to read agent instruction file"));
        assert!(message.contains(&path.display().to_string()));

        let agent = tempdir().unwrap();
        std::fs::write(agent.path().join(AGENTS_MD_FILENAME), "agent guidance").unwrap();
        let error = load_agents_md(None, agent.path(), Some(home.path())).unwrap_err();
        let message = format!("{error:#}");
        assert!(message.contains("failed to read workspace instruction file"));
        assert!(message.contains(&path.display().to_string()));
    }
}

#[test]
fn loads_agent_and_workspace_agents_md() {
    let dir = tempdir().unwrap();
    let agent_home = dir.path().join("agent");
    let workspace = dir.path().join("workspace");
    std::fs::create_dir_all(&agent_home).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::write(agent_home.join(AGENTS_MD_FILENAME), "agent rules\n").unwrap();
    std::fs::write(workspace.join(AGENTS_MD_FILENAME), "workspace rules\n").unwrap();

    let loaded = load_agents_md(None, &agent_home, Some(&workspace)).unwrap();

    assert_eq!(
        loaded
            .agent_source
            .as_ref()
            .map(|source| source.kind.clone()),
        Some(AgentsMdKind::AgentsMd)
    );
    assert_eq!(
        loaded
            .workspace_source
            .as_ref()
            .map(|source| source.kind.clone()),
        Some(AgentsMdKind::AgentsMd)
    );
}

#[test]
fn uses_workspace_claude_md_only_as_fallback() {
    let dir = tempdir().unwrap();
    let agent_home = dir.path().join("agent");
    let workspace = dir.path().join("workspace");
    std::fs::create_dir_all(&agent_home).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::write(workspace.join(CLAUDE_MD_FILENAME), "legacy rules\n").unwrap();

    let loaded = load_agents_md(None, &agent_home, Some(&workspace)).unwrap();

    assert_eq!(
        loaded
            .workspace_source
            .as_ref()
            .map(|source| source.kind.clone()),
        Some(AgentsMdKind::ClaudeMdFallback)
    );

    std::fs::write(workspace.join(AGENTS_MD_FILENAME), "new rules\n").unwrap();
    let loaded = load_agents_md(None, &agent_home, Some(&workspace)).unwrap();
    assert_eq!(
        loaded
            .workspace_source
            .as_ref()
            .map(|source| source.kind.clone()),
        Some(AgentsMdKind::AgentsMd)
    );
}

#[test]
fn loaded_agents_md_does_not_serialize_content() {
    let loaded = LoadedAgentsMd {
        user_global_source: None,
        agent_source: Some(AgentsMdSource {
            scope: AgentsMdScope::Agent,
            kind: AgentsMdKind::AgentsMd,
            path: PathBuf::from("/tmp/agent/AGENTS.md"),
            content: "secret agent content".into(),
        }),
        agent_status: AgentsMdLoadStatus::Loaded,
        workspace_source: None,
        ..LoadedAgentsMd::default()
    };

    let json = serde_json::to_value(&loaded).unwrap();
    assert_eq!(json["agent_source"]["path"], "/tmp/agent/AGENTS.md");
    assert!(json["agent_source"]["content"].is_null());
}

#[test]
fn loads_user_global_agent_and_workspace_guidance_layers() {
    let dir = tempdir().unwrap();
    let user_home = dir.path().join("user");
    let agent_home = dir.path().join("agent");
    let workspace = dir.path().join("workspace");
    std::fs::create_dir_all(user_home.join(".agents")).unwrap();
    std::fs::create_dir_all(&agent_home).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::write(
        user_home.join(".agents").join(AGENTS_MD_FILENAME),
        "global\n",
    )
    .unwrap();
    std::fs::write(agent_home.join(AGENTS_MD_FILENAME), "agent\n").unwrap();
    std::fs::write(workspace.join(AGENTS_MD_FILENAME), "workspace\n").unwrap();

    let loaded = load_agents_md(Some(&user_home), &agent_home, Some(&workspace)).unwrap();

    assert_eq!(
        loaded
            .user_global_source
            .as_ref()
            .map(|source| source.scope.clone()),
        Some(AgentsMdScope::UserGlobal)
    );
    assert!(loaded.agent_source.is_some());
    assert!(loaded.workspace_source.is_some());
    assert_eq!(loaded.user_global_status, AgentsMdLoadStatus::Loaded);
    assert_eq!(loaded.agent_status, AgentsMdLoadStatus::Loaded);
    assert_eq!(loaded.workspace_status, AgentsMdLoadStatus::Loaded);
}

#[test]
fn reports_missing_and_unavailable_instruction_roots() {
    let dir = tempdir().unwrap();
    let agent_home = dir.path().join("agent");
    std::fs::create_dir_all(&agent_home).unwrap();

    let loaded = load_agents_md(None, &agent_home, None).unwrap();

    assert_eq!(
        loaded.user_global_status,
        AgentsMdLoadStatus::RootUnavailable
    );
    assert_eq!(loaded.agent_status, AgentsMdLoadStatus::NotFound);
    assert_eq!(loaded.workspace_status, AgentsMdLoadStatus::RootUnavailable);
}

#[test]
fn unreadable_instruction_error_includes_scope_and_path() {
    let dir = tempdir().unwrap();
    let user_home = dir.path().join("user");
    let agents_md = user_home.join(".agents").join(AGENTS_MD_FILENAME);
    std::fs::create_dir_all(&agents_md).unwrap();

    let error = load_agents_md(Some(&user_home), dir.path(), None).unwrap_err();
    let message = format!("{error:#}");

    assert!(message.contains("failed to read user-global instruction file"));
    assert!(message.contains(&agents_md.display().to_string()));
}

#[test]
fn user_global_and_agent_guidance_survive_workspace_switches() {
    let dir = tempdir().unwrap();
    let user_home = dir.path().join("user");
    let agent_home = dir.path().join("agent");
    let workspace_a = dir.path().join("workspace-a");
    let workspace_b = dir.path().join("workspace-b");
    std::fs::create_dir_all(user_home.join(".agents")).unwrap();
    std::fs::create_dir_all(&agent_home).unwrap();
    std::fs::create_dir_all(&workspace_a).unwrap();
    std::fs::create_dir_all(&workspace_b).unwrap();
    let user_global_path = user_home.join(".agents").join(AGENTS_MD_FILENAME);
    let agent_path = agent_home.join(AGENTS_MD_FILENAME);
    let workspace_a_path = workspace_a.join(AGENTS_MD_FILENAME);
    let workspace_b_path = workspace_b.join(AGENTS_MD_FILENAME);
    std::fs::write(&user_global_path, "global\n").unwrap();
    std::fs::write(&agent_path, "agent\n").unwrap();
    std::fs::write(&workspace_a_path, "workspace a\n").unwrap();
    std::fs::write(&workspace_b_path, "workspace b\n").unwrap();

    let loaded_a = load_agents_md(Some(&user_home), &agent_home, Some(&workspace_a)).unwrap();
    let loaded_b = load_agents_md(Some(&user_home), &agent_home, Some(&workspace_b)).unwrap();

    assert_eq!(
        loaded_a
            .user_global_source
            .as_ref()
            .map(|source| &source.path),
        Some(&user_global_path)
    );
    assert_eq!(
        loaded_b
            .user_global_source
            .as_ref()
            .map(|source| &source.path),
        Some(&user_global_path)
    );
    assert_eq!(
        loaded_a.agent_source.as_ref().map(|source| &source.path),
        Some(&agent_path)
    );
    assert_eq!(
        loaded_b.agent_source.as_ref().map(|source| &source.path),
        Some(&agent_path)
    );
    assert_eq!(
        loaded_a
            .workspace_source
            .as_ref()
            .map(|source| &source.path),
        Some(&workspace_a_path)
    );
    assert_eq!(
        loaded_b
            .workspace_source
            .as_ref()
            .map(|source| &source.path),
        Some(&workspace_b_path)
    );
}
