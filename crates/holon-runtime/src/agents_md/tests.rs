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
            truncated: false,
            total_chars: "secret agent content".chars().count(),
        }),
        agent_status: AgentsMdLoadStatus::Loaded,
        workspace_source: None,
        ..LoadedAgentsMd::default()
    };

    let json = serde_json::to_value(&loaded).unwrap();
    assert_eq!(json["agent_source"]["path"], "/tmp/agent/AGENTS.md");
    assert_eq!(json["agent_source"]["truncated"], false);
    assert_eq!(
        json["agent_source"]["total_chars"],
        "secret agent content".chars().count()
    );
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

#[test]
fn oversized_workspace_agents_md_and_claude_md_truncate_without_mutating_file() {
    for (filename, expected_kind) in [
        (AGENTS_MD_FILENAME, AgentsMdKind::AgentsMd),
        (CLAUDE_MD_FILENAME, AgentsMdKind::ClaudeMdFallback),
    ] {
        let dir = tempdir().unwrap();
        let agent_home = dir.path().join("agent");
        let workspace = dir.path().join("workspace");
        std::fs::create_dir_all(&agent_home).unwrap();
        std::fs::create_dir_all(&workspace).unwrap();

        let line = "规则说明：workspace rule line with UTF-8 字符\n";
        let mut raw = String::new();
        while raw.chars().count() <= AGENTS_MD_FILE_SOFT_LIMIT_CHARS + 500 {
            raw.push_str(line);
        }
        raw.push_str("WORKSPACE_TAIL_SENTINEL\n");
        let expected_total = raw.chars().count();
        let file_path = workspace.join(filename);
        std::fs::write(&file_path, &raw).unwrap();

        let deduper = AgentsMdWarningDeduper::default();
        let loaded = load_agents_md_with_deduper(
            "agent-ws-trunc",
            None,
            &agent_home,
            Some(&workspace),
            &deduper,
        )
        .unwrap();

        let ws = loaded.workspace_source.as_ref().expect("workspace source");
        assert_eq!(ws.kind, expected_kind);
        assert!(ws.truncated);
        assert_eq!(ws.total_chars, expected_total);
        assert!(ws.content.chars().count() <= AGENTS_MD_FILE_SOFT_LIMIT_CHARS);
        assert!(ws.content.chars().count() > AGENTS_MD_FILE_SOFT_LIMIT_CHARS / 2);
        assert!(!ws.content.contains("WORKSPACE_TAIL_SENTINEL"));

        let view = crate::types::LoadedAgentsMdView::from(&loaded);
        let ws_view = view.workspace_source.expect("workspace view");
        assert!(ws_view.truncated);
        assert_eq!(ws_view.total_chars, expected_total);

        let warnings = loaded.budget_warnings();
        assert_eq!(warnings.len(), 1);
        assert_eq!(warnings[0].kind, "file_soft_limit_exceeded");
        assert_eq!(warnings[0].char_count, expected_total);
        assert!(warnings[0].message.contains("truncated to"));

        // Source file on disk must remain untouched.
        assert_eq!(std::fs::read_to_string(&file_path).unwrap(), raw);
    }
}

#[test]
fn oversized_agent_and_user_global_sources_are_not_truncated_and_shared_oversized_file_deduplicates(
) {
    let dir = tempdir().unwrap();
    let user_home = dir.path().join("user");
    let agent_home = dir.path().join("agent");
    std::fs::create_dir_all(user_home.join(".agents")).unwrap();
    std::fs::create_dir_all(&agent_home).unwrap();

    let user_raw = format!(
        "{}USER_TAIL",
        "u".repeat(AGENTS_MD_FILE_SOFT_LIMIT_CHARS + 100)
    );
    let agent_raw = format!(
        "{}AGENT_TAIL",
        "a".repeat(AGENTS_MD_FILE_SOFT_LIMIT_CHARS + 200)
    );
    std::fs::write(
        user_home.join(".agents").join(AGENTS_MD_FILENAME),
        &user_raw,
    )
    .unwrap();
    std::fs::write(agent_home.join(AGENTS_MD_FILENAME), &agent_raw).unwrap();

    // Passing agent_home as workspace_anchor with an oversized file must still
    // deduplicate workspace against agent_source BEFORE workspace truncation.
    let deduper = AgentsMdWarningDeduper::default();
    let loaded = load_agents_md_with_deduper(
        "agent-shared-oversized",
        Some(&user_home),
        &agent_home,
        Some(&agent_home),
        &deduper,
    )
    .unwrap();

    let user_src = loaded.user_global_source.as_ref().unwrap();
    assert!(!user_src.truncated);
    assert_eq!(user_src.total_chars, user_raw.chars().count());
    assert!(user_src.content.ends_with("USER_TAIL"));

    let agent_src = loaded.agent_source.as_ref().unwrap();
    assert!(!agent_src.truncated);
    assert_eq!(agent_src.total_chars, agent_raw.chars().count());
    assert!(agent_src.content.ends_with("AGENT_TAIL"));

    assert!(loaded.workspace_source.is_none());
    assert_eq!(
        loaded.workspace_status,
        AgentsMdLoadStatus::DuplicateOfAgentScope
    );
}

#[test]
fn budget_warnings_are_deduplicated_by_agent_id_and_warning_fingerprint() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use tracing::Level;
    use tracing_subscriber::layer::{Context, SubscriberExt};
    use tracing_subscriber::Layer;

    struct WarnCounter(Arc<AtomicUsize>);
    impl<S: tracing::Subscriber> Layer<S> for WarnCounter {
        fn on_event(&self, event: &tracing::Event<'_>, _ctx: Context<'_, S>) {
            if *event.metadata().level() == Level::WARN {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
        }
    }

    let dir = tempdir().unwrap();
    let agent_a = dir.path().join("agent-a");
    let agent_b = dir.path().join("agent-b");
    std::fs::create_dir_all(&agent_a).unwrap();
    std::fs::create_dir_all(&agent_b).unwrap();

    let oversized_v1 = "a".repeat(AGENTS_MD_FILE_SOFT_LIMIT_CHARS + 50);
    let oversized_v2 = "a".repeat(AGENTS_MD_FILE_SOFT_LIMIT_CHARS + 120);
    std::fs::write(agent_a.join(AGENTS_MD_FILENAME), &oversized_v1).unwrap();
    std::fs::write(agent_b.join(AGENTS_MD_FILENAME), &oversized_v1).unwrap();

    let count = Arc::new(AtomicUsize::new(0));
    let subscriber = tracing_subscriber::registry().with(WarnCounter(Arc::clone(&count)));
    let deduper = AgentsMdWarningDeduper::default();

    tracing::subscriber::with_default(subscriber, || {
        // First load for agent-a emits 1 WARN.
        load_agents_md_with_deduper("agent-a", None, &agent_a, None, &deduper).unwrap();
        assert_eq!(count.load(Ordering::SeqCst), 1);

        // Repeated loads for agent-a with unchanged content emit 0 additional WARNs.
        load_agents_md_with_deduper("agent-a", None, &agent_a, None, &deduper).unwrap();
        load_agents_md_with_deduper("agent-a", None, &agent_a, None, &deduper).unwrap();
        assert_eq!(count.load(Ordering::SeqCst), 1);

        // Different agent_id with identical oversized content emits its own WARN.
        load_agents_md_with_deduper("agent-b", None, &agent_b, None, &deduper).unwrap();
        assert_eq!(count.load(Ordering::SeqCst), 2);
        load_agents_md_with_deduper("agent-b", None, &agent_b, None, &deduper).unwrap();
        assert_eq!(count.load(Ordering::SeqCst), 2);

        // Changing oversized content changes the warning fingerprint and emits once.
        std::fs::write(agent_a.join(AGENTS_MD_FILENAME), &oversized_v2).unwrap();
        load_agents_md_with_deduper("agent-a", None, &agent_a, None, &deduper).unwrap();
        assert_eq!(count.load(Ordering::SeqCst), 3);
        load_agents_md_with_deduper("agent-a", None, &agent_a, None, &deduper).unwrap();
        assert_eq!(count.load(Ordering::SeqCst), 3);

        // Compacting back under budget clears dedup state with 0 WARNs.
        std::fs::write(agent_a.join(AGENTS_MD_FILENAME), "compact rules").unwrap();
        load_agents_md_with_deduper("agent-a", None, &agent_a, None, &deduper).unwrap();
        assert_eq!(count.load(Ordering::SeqCst), 3);

        // Growing over budget again later re-emits WARN.
        std::fs::write(agent_a.join(AGENTS_MD_FILENAME), &oversized_v1).unwrap();
        load_agents_md_with_deduper("agent-a", None, &agent_a, None, &deduper).unwrap();
        assert_eq!(count.load(Ordering::SeqCst), 4);
    });
}
