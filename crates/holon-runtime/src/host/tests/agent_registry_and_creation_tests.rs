#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn public_named_agents_require_explicit_creation() {
    let (_home, host) = test_host();

    let error = host
        .get_public_agent("release-bot")
        .await
        .err()
        .expect("missing public agent should not be auto-created");
    assert!(error.to_string().contains("not found"));

    let created = host.create_named_agent("release-bot", None).await.unwrap();
    assert_eq!(created.kind, AgentKind::Named);
    assert_eq!(created.visibility, AgentVisibility::Public);
    assert_eq!(created.ownership(), AgentOwnership::SelfOwned);
    assert_eq!(created.profile_preset(), AgentProfilePreset::PublicNamed);
    let relations = host
        .runtime_db()
        .agent_canonical_relations()
        .latest("release-bot")
        .unwrap()
        .unwrap();
    assert_eq!(
        relations.sources.durability,
        Some(crate::types::AgentCanonicalValueSource::Canonical)
    );
    assert_eq!(
        relations.sources.lifecycle_attachment,
        Some(crate::types::AgentCanonicalValueSource::Canonical)
    );
    assert_eq!(
        relations.sources.capability_policy,
        Some(crate::types::AgentCanonicalValueSource::Canonical)
    );
    assert_eq!(
        relations.sources.message_policy,
        Some(crate::types::AgentCanonicalValueSource::Canonical)
    );
    let agent_home = host.agent_data_dir("release-bot");
    assert!(agent_home.join("AGENTS.md").is_file());
    assert!(std::fs::read_to_string(agent_home.join("AGENTS.md"))
        .unwrap()
        .contains("## Holon Agent Home"));
    assert!(agent_home.join("memory/self.md").is_file());
    assert!(agent_home.join("memory/operator.md").is_file());
    assert!(agent_home.join("notes").is_dir());
    assert!(agent_home.join("work").is_dir());
    assert!(agent_home.join("tmp").is_dir());
    assert!(agent_home.join("skills").is_dir());
    assert!(agent_home.join(".holon/state").is_dir());
    assert!(agent_home.join(".holon/ledger").is_dir());
    assert!(agent_home.join(".holon/indexes").is_dir());
    assert!(agent_home.join(".holon/cache").is_dir());

    let runtime = host.get_public_agent("release-bot").await.unwrap();
    assert_eq!(
        runtime.agent_summary().await.unwrap().identity.agent_id,
        "release-bot"
    );

    let listed = host
        .list_agents()
        .await
        .unwrap()
        .into_iter()
        .map(|summary| summary.identity.agent_id.clone())
        .collect::<Vec<_>>();
    assert!(listed.contains(&host.config().default_agent_id));
    assert!(listed.contains(&"release-bot".to_string()));
}

#[cfg(any(holon_lib_test_shard = "d", holon_lib_test_shard = "core-b"))]
#[tokio::test]
async fn first_public_named_agent_becomes_default_after_restart() {
    let (home, host) = empty_test_host();
    let mut startup_config = host.config().as_ref().clone();
    // The test runner may itself be hosted with HOLON_AGENT_ID set.
    startup_config.default_agent_id = "unconfigured-default".into();
    startup_config.default_agent_explicitly_configured = false;
    host.inner.registry.replace_config(startup_config.clone());

    let created = host
        .create_public_named_agent("first-onboarding", None, None, None)
        .await
        .unwrap();
    assert_eq!(created.identity.agent_id, "first-onboarding");
    assert_eq!(host.config().default_agent_id, "first-onboarding");
    host.shutdown().await.unwrap();

    let restarted =
        RuntimeHost::new_with_provider(startup_config, Arc::new(StubProvider::new("done")))
            .unwrap();
    assert_eq!(restarted.config().default_agent_id, "first-onboarding");
    let listed = restarted
        .list_agents()
        .await
        .unwrap()
        .into_iter()
        .map(|summary| summary.identity.agent_id.clone())
        .collect::<Vec<_>>();
    assert_eq!(listed, vec!["first-onboarding".to_string()]);
    restarted.shutdown().await.unwrap();
    drop(home);
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn explicitly_selected_missing_default_is_not_created_or_replaced_after_restart() {
    let (home, initial) = empty_test_host();
    let mut config = initial.config().as_ref().clone();
    initial.shutdown().await.unwrap();
    drop(initial);
    config.default_agent_id = "configured-a".into();
    config.default_agent_explicitly_configured = true;
    let provider = Arc::new(StubProvider::new("done"));
    let host = RuntimeHost::new_with_provider(config.clone(), provider.clone()).unwrap();

    assert!(host.configured_default_agent_id().unwrap().is_none());
    let error = host.default_runtime().await.err().expect("A is missing");
    assert!(
        error
            .to_string()
            .contains("configured default agent configured-a is unavailable"),
        "{error:#}"
    );
    host.create_public_named_agent("diagnostic-b", None, None, None)
        .await
        .unwrap();
    assert_eq!(host.config().default_agent_id, "configured-a");
    assert!(host
        .agent_identity_record("configured-a")
        .unwrap()
        .is_none());
    host.shutdown().await.unwrap();
    drop(host);

    let restarted = RuntimeHost::new_with_provider(config, provider).unwrap();
    assert_eq!(restarted.config().default_agent_id, "configured-a");
    assert!(restarted.configured_default_agent_id().unwrap().is_none());
    let listed = restarted.list_agents().await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].identity.agent_id, "diagnostic-b");
    restarted.shutdown().await.unwrap();
    drop(home);
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn named_agent_template_resolution_uses_user_home_not_config_home() {
    struct HomeGuard(Option<String>);

    impl Drop for HomeGuard {
        fn drop(&mut self) {
            match &self.0 {
                Some(value) => std::env::set_var("HOME", value),
                None => std::env::remove_var("HOME"),
            }
        }
    }

    let config_home = tempdir().unwrap();
    let os_home = tempdir().unwrap();
    write_test_model_config(config_home.path());

    let worker = os_home
        .path()
        .join(".agents")
        .join("agent_templates")
        .join("worker");
    fs::create_dir_all(&worker).unwrap();
    fs::write(
        worker.join("AGENTS.md"),
        "# User worker\n\nfrom user home\n",
    )
    .unwrap();

    let _env_lock = crate::test_env::lock_env();
    let _home_guard = HomeGuard(std::env::var("HOME").ok());
    std::env::set_var("HOME", os_home.path());
    let config = AppConfig::load_with_home(Some(config_home.path().to_path_buf())).unwrap();
    let host = RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("done"))).unwrap();

    host.create_named_agent("worker-bot", Some("worker"))
        .await
        .unwrap();

    let agents_md =
        fs::read_to_string(host.agent_data_dir("worker-bot").join("AGENTS.md")).unwrap();
    assert!(agents_md.starts_with("# User worker\n\nfrom user home\n"));
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn public_named_agent_degraded_template_can_be_repaired_without_recreation() {
    let (home, host) = test_host();

    let created = host
        .create_public_named_agent("late-template", Some("late"), None, None)
        .await
        .unwrap();
    assert_eq!(created.receipt.stage, AgentCreateStage::Degraded);
    assert_eq!(
        created.receipt.bootstrap.template.status,
        AgentBootstrapStepStatus::Failed
    );
    assert_eq!(created.identity.agent_id, "late-template");
    assert!(host.public_agent_detail("late-template").is_ok());
    assert!(
        host.get_public_agent("late-template").await.is_ok(),
        "a template failure must not make the committed Agent unusable"
    );

    let template_dir = home.path().join(".agents/agent_templates/late");
    fs::create_dir_all(&template_dir).unwrap();
    fs::write(
        template_dir.join("AGENTS.md"),
        "# Late template\n\nrepaired\n",
    )
    .unwrap();

    let repaired = host.repair_public_agent("late-template").await.unwrap();
    assert_eq!(
        repaired.bootstrap.as_ref().unwrap().status,
        AgentBootstrapStatus::Ready
    );
    assert_eq!(repaired.identity.agent_id, created.identity.agent_id);
    assert!(
        fs::read_to_string(host.agent_data_dir("late-template").join("AGENTS.md"))
            .unwrap()
            .starts_with("# Late template\n\nrepaired\n")
    );
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn public_named_agent_repair_does_not_overwrite_user_agents_md() {
    let (home, host) = test_host();
    let created = host
        .create_public_named_agent("dirty-template", Some("late"), None, None)
        .await
        .unwrap();
    assert_eq!(created.receipt.stage, AgentCreateStage::Degraded);

    let agents_md = host.agent_data_dir("dirty-template").join("AGENTS.md");
    fs::write(&agents_md, "# User instructions\n\nkeep me\n").unwrap();
    let template_dir = home.path().join(".agents/agent_templates/late");
    fs::create_dir_all(&template_dir).unwrap();
    fs::write(template_dir.join("AGENTS.md"), "# Runtime template\n").unwrap();

    let repaired = host.repair_public_agent("dirty-template").await.unwrap();
    let bootstrap = repaired.bootstrap.as_ref().unwrap();
    assert_eq!(bootstrap.status, AgentBootstrapStatus::Degraded);
    assert_eq!(bootstrap.template.status, AgentBootstrapStepStatus::Failed);
    assert!(bootstrap
        .template
        .last_error
        .as_deref()
        .unwrap()
        .contains("refuses to overwrite user content"));
    assert_eq!(
        fs::read_to_string(agents_md).unwrap(),
        "# User instructions\n\nkeep me\n"
    );
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn unloaded_list_agent_entries_uses_startup_projection_without_agent_json() {
    let home = tempdir().unwrap();
    write_test_model_config(home.path());
    let config = AppConfig::load_with_home(Some(home.path().to_path_buf())).unwrap();
    let runtime_db =
        RuntimeDb::open_and_migrate(config.runtime_db_path(), config.runtime_db_lock_path())
            .unwrap();
    let identity = AgentIdentityRecord::new(
        "release-bot",
        AgentKind::Named,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    runtime_db.agent_identities().upsert(&identity).unwrap();
    let mut state = AgentState::new("release-bot");
    state.status = AgentStatus::Asleep;
    runtime_db
        .agent_states()
        .upsert_for_fixture(&state)
        .unwrap();

    let now = Utc::now();
    runtime_db
        .queue_entries()
        .upsert(&QueueEntryRecord {
            message_id: "unloaded-interrupted".into(),
            agent_id: identity.agent_id.clone(),
            priority: Priority::Normal,
            status: QueueEntryStatus::Interrupted,
            created_at: now,
            updated_at: now,
        })
        .unwrap();

    let host = RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("ok"))).unwrap();
    assert!(!host
        .agent_data_dir("release-bot")
        .join(".holon/state/agent.json")
        .exists());

    let reads = host
        .runtime_db()
        .reader_pool_stats_for_tests()
        .checkout_attempts;
    let entry = host
        .list_agent_entries()
        .await
        .unwrap()
        .into_iter()
        .find(|entry| entry.identity.agent_id == "release-bot")
        .expect("release-bot should be listed from DB-only state");
    assert_eq!(entry.status, AgentStatus::Asleep);
    assert_eq!(
        entry.scheduling_posture.posture,
        crate::types::AgentSchedulingPosture::HasQueuedInput
    );
    assert_eq!(
        host.runtime_db()
            .reader_pool_stats_for_tests()
            .checkout_attempts,
        reads
    );
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn list_agent_entries_for_parent_matches_canonical_lineage_parent() {
    let (_home, host) = test_host();
    let parent = AgentIdentityRecord::new(
        "parent-agent",
        AgentKind::Named,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    let child = AgentIdentityRecord::new(
        "lineage-child",
        AgentKind::Named,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    )
    .with_lineage_parent_agent_id(Some(parent.agent_id.clone()));
    let unrelated = AgentIdentityRecord::new(
        "unrelated-agent",
        AgentKind::Named,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    let identities = [parent, child, unrelated];
    for identity in identities {
        host.append_agent_identity(&identity).unwrap();
        host.runtime_db()
            .agent_identities()
            .upsert(&identity)
            .unwrap();
    }

    let entries = host
        .list_agent_entries_for_parent(Some("parent-agent"))
        .await
        .unwrap();
    let scoped = host
        .runtime_db()
        .with_read_scope(crate::runtime_db::RuntimeDbReadScope::new(
            std::time::Instant::now() + Duration::from_secs(30),
        ));
    let reference = host
        .list_agent_entries_for_parent_scoped(Some("parent-agent"), &scoped)
        .unwrap();
    assert_cold_roster_matches_storage(&entries, reference.iter().map(|entry| &**entry));
    assert_eq!(
        entries
            .iter()
            .map(|entry| entry.identity.agent_id.as_str())
            .collect::<Vec<_>>(),
        vec!["lineage-child"]
    );
}

fn append_public_identity(host: &RuntimeHost, agent_id: &str) -> AgentIdentityRecord {
    let identity = AgentIdentityRecord::new(
        agent_id,
        AgentKind::Named,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    host.append_agent_identity(&identity).unwrap();
    host.runtime_db()
        .agent_identities()
        .upsert(&identity)
        .unwrap();
    identity
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn dynamic_roster_flattens_nested_supervision_and_pages_folded_children() -> Result<()> {
    use holon_domain::{AgentLifecycleAttachment, OperatorAttentionKind};

    let (_home, host) = test_host();
    let db = host.runtime_db();
    let root = append_public_identity(&host, "roster-root");
    let historical = AgentIdentityRecord::new(
        "historical-independent",
        AgentKind::Named,
        AgentVisibility::Private,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    )
    .with_lineage_parent_agent_id(Some(root.agent_id.clone()));
    db.agent_identities().upsert(&historical)?;
    for (id, parent) in [("roster-a", "roster-root"), ("roster-b", "roster-a")] {
        let task = format!("fixture-task-{id}");
        let mut child = AgentIdentityRecord::new(
            id,
            AgentKind::Child,
            AgentVisibility::Private,
            AgentOwnership::ParentSupervised,
            AgentProfilePreset::PrivateChild,
            Some(parent.into()),
            Some(task.clone()),
        );
        child.updated_at = root.updated_at;
        db.agent_identities().upsert(&child)?;
        let relations = supervised_creation_records(&child, parent, &task, None);
        db.agent_canonical_relations()
            .upsert_supervision(relations.supervision.as_ref().unwrap())?;
    }

    let entry = |id: &str| -> Result<_> {
        Ok(host
            .agent_roster_snapshot()?
            .agents
            .into_iter()
            .find(|entry| entry.agent.identity.agent_id == id)
            .map(|entry| entry.agent))
    };
    let independent = entry("historical-independent")?.unwrap();
    assert_eq!(independent.roster.lifecycle_attachment, AgentLifecycleAttachment::Independent);
    assert_eq!(independent.roster.root_supervisor_agent_id, None);
    assert_eq!(entry("roster-root")?.unwrap().roster.folded_subagent_count, 2);
    assert!(entry("roster-b")?.is_none());
    let first = host.subagent_list_page_scoped(db, "roster-root", SubagentFilter::Folded, 1, None)?.unwrap();
    assert_eq!(first.subagents[0].identity.agent_id, "roster-a");
    let next = host.subagent_list_page_scoped(db, "roster-root", SubagentFilter::Folded, 1, first.next_key)?.unwrap();
    assert_eq!(next.subagents[0].identity.agent_id, "roster-b");
    assert_eq!(next.subagents[0].direct_supervisor_agent_id.as_deref(), Some("roster-a"));
    assert!(next.next_key.is_none());
    assert!(host.inner.runtimes.read().await.agents.is_empty());

    let mut state = AgentState::new("roster-b");
    state.status = AgentStatus::AwaitingTask;
    db.agent_states().upsert_for_fixture(&state)?;
    for id in ["historical-independent", "roster-a", "roster-b"] {
        if let Some(identity) = db.agent_identities().latest(id)? {
            host.cache_agent_identity(&identity)?;
        }
    }
    host.refresh_agent_list()?;
    let running = entry("roster-b")?.unwrap();
    assert_eq!(running.roster.root_supervisor_agent_id.as_deref(), Some("roster-root"));
    assert_eq!(running.roster.direct_supervisor_agent_id.as_deref(), Some("roster-a"));
    assert_eq!(entry("roster-root")?.unwrap().roster.folded_subagent_count, 1);
    assert!(host.list_agent_entries().await?.iter().any(|entry| entry.identity.agent_id == "roster-b"));

    state.status = AgentStatus::Asleep;
    state.projection_recovery_pause = Some(holon_domain::ProjectionRecoveryPause {
        old_workspace_id: "missing-workspace".into(),
        old_execution_root_id: "missing-root".into(),
        reason: "fixture worktree is missing".into(),
        paused_at: root.updated_at,
        agent_home_confirmed_at: None,
    });
    db.agent_states().upsert_for_fixture(&state)?;
    let attention = entry("roster-b")?.unwrap().roster.operator_attention.unwrap();
    assert_eq!(attention.kind, OperatorAttentionKind::Blocked);
    assert_eq!(attention.since, root.updated_at);
    assert_eq!(entry("roster-b")?.unwrap().roster.operator_attention, Some(attention));
    state.projection_recovery_pause = None;
    db.agent_states().upsert_for_fixture(&state)?;
    assert!(entry("roster-b")?.is_none());

    let now = Utc::now();
    db.queue_entries().upsert(&QueueEntryRecord {
        message_id: "fixture-new-input".into(),
        agent_id: "roster-b".into(),
        priority: Priority::Normal,
        status: QueueEntryStatus::Queued,
        created_at: now,
        updated_at: now,
    })?;
    let queued = entry("roster-b")?.unwrap();
    assert_eq!(queued.pending, 1);
    assert!(queued.roster.operator_attention.is_none());
    assert!(host.inner.runtimes.read().await.agents.is_empty());
    host.shutdown().await?;
    Ok(())
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn parked_deletion_needs_attention_enters_roster_without_loading_or_folding() -> Result<()> {
    use holon_domain::{
        AgentDeletionFailureKind, AgentDeletionJob, AgentDeletionMode, AgentDeletionPhase,
        AgentDeletionRequiredInput, AgentDeletionStatus, AgentLifecycleAttachment,
        OperatorAttentionKind,
    };

    let (_home, host) = test_host();
    let db = host.runtime_db();
    let root = append_public_identity(&host, "del-root");
    let parked_at = root.updated_at + chrono::Duration::seconds(30);

    let make_job = |deletion_id: &str, agent_id: &str, status: AgentDeletionStatus| {
        AgentDeletionJob {
            deletion_id: deletion_id.into(),
            agent_id: agent_id.into(),
            mode: AgentDeletionMode::Delete,
            status,
            phase: AgentDeletionPhase::Home,
            requested_by: "operator".into(),
            expected_identity_revision: 1,
            cascade_supervised_children: false,
            archive_path: None,
            attempts: 3,
            last_error: Some("fixture blocker".into()),
            failure_kind: (status == AgentDeletionStatus::NeedsAttention)
                .then_some(AgentDeletionFailureKind::TerminalInvariant),
            required_input: (status == AgentDeletionStatus::NeedsAttention)
                .then_some(AgentDeletionRequiredInput::OwnershipResolution),
            abandon_cleanup: None,
            next_attempt_at: None,
            created_at: root.updated_at,
            updated_at: parked_at,
            completed_at: (status == AgentDeletionStatus::Completed).then_some(parked_at),
            residue_verified_at: None,
        }
    };

    let insert_job = |job: &AgentDeletionJob| -> Result<()> {
        let status_str = serde_json::to_value(job.status)?
            .as_str()
            .unwrap()
            .to_string();
        let phase_str = serde_json::to_value(job.phase)?
            .as_str()
            .unwrap()
            .to_string();
        let payload = serde_json::to_string(job)?;
        db.transaction(|tx| {
            tx.execute(
                "INSERT INTO agent_deletion_jobs
                 (deletion_id, agent_id, status, phase, created_at, updated_at, completed_at, payload_json)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                rusqlite::params![
                    job.deletion_id,
                    job.agent_id,
                    status_str,
                    phase_str,
                    job.created_at.to_rfc3339(),
                    job.updated_at.to_rfc3339(),
                    job.completed_at.map(|ts| ts.to_rfc3339()),
                    payload,
                ],
            )?;
            Ok(())
        })
    };

    // Real parked deletion: Deleting + NeedsAttention under del-root.
    let mut parked_child = AgentIdentityRecord::new(
        "del-child-parked",
        AgentKind::Child,
        AgentVisibility::Private,
        AgentOwnership::ParentSupervised,
        AgentProfilePreset::PrivateChild,
        Some("del-root".into()),
        Some("task-del-parked".into()),
    );
    parked_child.status = AgentRegistryStatus::Deleting;
    db.agent_identities().upsert(&parked_child)?;
    let relations = supervised_creation_records(&parked_child, "del-root", "task-del-parked", None);
    db.agent_canonical_relations()
        .upsert_supervision(relations.supervision.as_ref().unwrap())?;
    let mut parked_job = make_job(
        "del-job-parked",
        "del-child-parked",
        AgentDeletionStatus::NeedsAttention,
    );
    insert_job(&parked_job)?;
    host.cache_agent_identity(&parked_child)?;

    // Negative cases: Running, RetryableFailed, Completed (Deleted), Abandoned (Active).
    for (id, status, job_status) in [
        (
            "del-running",
            AgentRegistryStatus::Deleting,
            AgentDeletionStatus::Running,
        ),
        (
            "del-retryable",
            AgentRegistryStatus::Deleting,
            AgentDeletionStatus::RetryableFailed,
        ),
        (
            "del-completed",
            AgentRegistryStatus::Deleted,
            AgentDeletionStatus::Completed,
        ),
        (
            "del-abandoned",
            AgentRegistryStatus::Active,
            AgentDeletionStatus::Abandoned,
        ),
    ] {
        let mut identity = AgentIdentityRecord::new(
            id,
            AgentKind::Named,
            AgentVisibility::Public,
            AgentOwnership::SelfOwned,
            AgentProfilePreset::PublicNamed,
            None,
            None,
        );
        identity.status = status;
        db.agent_identities().upsert(&identity)?;
        insert_job(&make_job(&format!("job-{id}"), id, job_status))?;
        host.cache_agent_identity(&identity)?;
    }
    host.refresh_agent_list()?;

    let snapshot = host.agent_roster_snapshot()?;
    let snap_entry = |id: &str| {
        snapshot
            .agents
            .iter()
            .find(|entry| entry.agent.identity.agent_id == id)
            .map(|entry| &entry.agent)
    };
    let parked = snap_entry("del-child-parked").expect("parked deletion must enter snapshot");
    assert_eq!(parked.identity.status, AgentRegistryStatus::Deleting);
    assert_eq!(
        parked.roster.lifecycle_attachment,
        AgentLifecycleAttachment::SupervisionAttached
    );
    assert_eq!(
        parked.roster.direct_supervisor_agent_id.as_deref(),
        Some("del-root")
    );
    assert_eq!(
        parked.roster.root_supervisor_agent_id.as_deref(),
        Some("del-root")
    );
    let attention = parked
        .roster
        .operator_attention
        .as_ref()
        .expect("parked deletion must project DeletionNeedsAttention");
    assert_eq!(attention.kind, OperatorAttentionKind::DeletionNeedsAttention);
    assert_eq!(attention.since, parked_at);

    assert!(snap_entry("del-running").is_none());
    assert!(snap_entry("del-retryable").is_none());
    assert!(snap_entry("del-completed").is_none());
    assert!(snap_entry("del-abandoned")
        .expect("abandoned Active identity stays listed")
        .roster
        .operator_attention
        .is_none());
    assert_eq!(
        snap_entry("del-root")
            .unwrap()
            .roster
            .folded_subagent_count,
        0
    );

    let list = host.list_agent_entries().await?;
    let list_parked = list
        .iter()
        .find(|entry| entry.identity.agent_id == "del-child-parked")
        .expect("parked deletion must enter /agents/list");
    assert_eq!(
        list_parked.roster.operator_attention.as_ref().map(|a| (a.kind, a.since)),
        Some((OperatorAttentionKind::DeletionNeedsAttention, parked_at))
    );
    assert!(!list.iter().any(|entry| matches!(
        entry.identity.agent_id.as_str(),
        "del-running" | "del-retryable" | "del-completed"
    )));

    // Folded pagination must exclude parked deletions; Active includes it without waking.
    let folded_page = host
        .subagent_list_page_scoped(db, "del-root", SubagentFilter::Folded, 20, None)?
        .unwrap();
    assert!(folded_page.subagents.is_empty());
    let active_page = host
        .subagent_list_page_scoped(db, "del-root", SubagentFilter::Active, 20, None)?
        .unwrap();
    assert_eq!(active_page.subagents.len(), 1);
    assert_eq!(active_page.subagents[0].identity.agent_id, "del-child-parked");
    assert!(host.inner.runtimes.read().await.agents.is_empty());

    // Leaving NeedsAttention (retry) removes it from snapshot and list.
    parked_job.status = AgentDeletionStatus::Pending;
    db.agent_deletions().update(&parked_job)?;
    host.refresh_agent_list_identity(&parked_child);
    assert!(!host
        .agent_roster_snapshot()?
        .agents
        .iter()
        .any(|entry| entry.agent.identity.agent_id == "del-child-parked"));
    assert!(!host
        .list_agent_entries()
        .await?
        .iter()
        .any(|entry| entry.identity.agent_id == "del-child-parked"));
    host.shutdown().await?;
    Ok(())
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn agent_scoped_operator_wait_without_work_item_enters_needs_you() -> Result<()> {
    use holon_domain::{
        AgentSchedulingPosture, OperatorAttentionKind, WaitConditionKind, WaitConditionRecord,
        WaitConditionStatus, WakeSource,
    };

    let (_home, host) = test_host();
    let db = host.runtime_db();
    let root = append_public_identity(&host, "wait-root");
    let child = AgentIdentityRecord::new(
        "wait-child",
        AgentKind::Child,
        AgentVisibility::Private,
        AgentOwnership::ParentSupervised,
        AgentProfilePreset::PrivateChild,
        Some("wait-root".into()),
        Some("task-wait-child".into()),
    );
    db.agent_identities().upsert(&child)?;
    let relations = supervised_creation_records(&child, "wait-root", "task-wait-child", None);
    db.agent_canonical_relations()
        .upsert_supervision(relations.supervision.as_ref().unwrap())?;
    let mut state = AgentState::new("wait-child");
    state.status = AgentStatus::Asleep;
    db.agent_states().upsert_for_fixture(&state)?;

    let wait_created = chrono::DateTime::from_timestamp_millis(
        (root.updated_at + chrono::Duration::seconds(15)).timestamp_millis(),
    )
    .expect("valid millisecond wait timestamp");
    let wait = WaitConditionRecord {
        id: "wait-agent-op".into(),
        agent_id: "wait-child".into(),
        work_item_id: None,
        status: WaitConditionStatus::Active,
        kind: WaitConditionKind::Operator,
        source: None,
        subject_ref: None,
        waiting_for: "approve deployment".into(),
        wake_sources: vec![WakeSource::OperatorInput],
        continuation: None,
        created_at: wait_created,
        updated_at: wait_created,
        expires_at: None,
        resolved_at: None,
        cancelled_at: None,
        turn_id: None,
        trigger_message_id: None,
        triggered_at: None,
    };
    db.wait_conditions().upsert(&wait)?;
    host.cache_agent_identity(&child)?;
    host.refresh_agent_list()?;

    let snap = host
        .agent_roster_snapshot()?
        .agents
        .into_iter()
        .find(|entry| entry.agent.identity.agent_id == "wait-child")
        .expect("agent-scoped operator wait must surface in snapshot")
        .agent;
    assert_eq!(
        snap.scheduling_posture.posture,
        AgentSchedulingPosture::WaitingForOperator
    );
    assert_eq!(snap.scheduling_posture.reason, "approve deployment");
    let attention = snap
        .roster
        .operator_attention
        .expect("agent-scoped operator wait must project operator_attention");
    assert_eq!(attention.kind, OperatorAttentionKind::WaitingForOperator);
    assert_eq!(attention.reason, "approve deployment");
    assert_eq!(attention.since, wait_created);

    let list_entry = host
        .list_agent_entries()
        .await?
        .into_iter()
        .find(|entry| entry.identity.agent_id == "wait-child")
        .expect("agent-scoped operator wait must surface in /agents/list");
    assert_eq!(
        list_entry.scheduling_posture.posture,
        AgentSchedulingPosture::WaitingForOperator
    );
    assert_eq!(list_entry.roster.operator_attention, Some(attention));
    host.shutdown().await?;
    Ok(())
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn manually_parked_work_item_attention_since_prefers_parked_at() -> Result<()> {
    use holon_domain::{AgentSchedulingPosture, OperatorAttentionKind, WorkItemPlanStatus};

    for legacy in [false, true] {
        let (_home, host) = test_host();
        let db = host.runtime_db();
        let root = append_public_identity(&host, "block-root");
        let mut work = WorkItemRecord::new(
            "block-root",
            "rollout awaiting operator choice",
            WorkItemState::Open,
        );
        work.plan_status = WorkItemPlanStatus::NeedsInput;
        let parked_at = chrono::DateTime::from_timestamp_millis(
            (root.updated_at + chrono::Duration::seconds(20)).timestamp_millis(),
        )
        .expect("valid millisecond parked_at");
        work.created_at = parked_at - chrono::Duration::seconds(10);
        work.parked_at = (!legacy).then_some(parked_at);
        // Objective/todo edits keep moving `updated_at` while the item stays
        // parked; attention `since` must stay on the entry timestamp (#5181 §2).
        work.updated_at = parked_at + chrono::Duration::seconds(40);
        db.work_items().insert_new(&work)?;
        let mut state = AgentState::new("block-root");
        state.status = AgentStatus::Asleep;
        state.current_work_item_id = Some(work.id.clone());
        db.agent_states().upsert_for_fixture(&state)?;
        host.refresh_agent_list()?;

        let snap = host
            .agent_roster_snapshot()?
            .agents
            .into_iter()
            .find(|entry| entry.agent.identity.agent_id == "block-root")
            .expect("manually parked agent must surface in roster snapshot")
            .agent;
        assert_eq!(
            snap.scheduling_posture.posture,
            AgentSchedulingPosture::WaitingForOperator
        );
        let attention = snap
            .roster
            .operator_attention
            .expect("manual park must project operator_attention");
        assert_eq!(attention.kind, OperatorAttentionKind::WaitingForOperator);
        assert_eq!(
            attention.since,
            if legacy { work.created_at } else { parked_at }
        );

        let list_entry = host
            .list_agent_entries()
            .await?
            .into_iter()
            .find(|entry| entry.identity.agent_id == "block-root")
            .expect("manually parked agent must surface in /agents/list");
        assert_eq!(list_entry.roster.operator_attention, Some(attention));
        host.shutdown().await?;
    }
    Ok(())
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn manual_park_stamp_survives_field_edits_until_unparked() -> Result<()> {
    use holon_domain::WorkItemPlanStatus;

    let (_home, host) = test_host();
    let owner = host.config().default_agent_id.clone();
    let runtime = host
        .activate_agent(&owner, RuntimeActivationReason::AgentLifecycle)
        .await?;
    let work = runtime
        .create_work_item("rollout objective".into(), None, None, Vec::new())
        .await?;
    assert_eq!(work.parked_at, None);

    let parked = runtime
        .update_work_item_fields(
            work.id.clone(),
            None,
            Some(WorkItemPlanStatus::NeedsInput),
            None,
            None,
            None,
        )
        .await?;
    let plan_stamp = parked
        .parked_at
        .expect("entering NeedsInput must stamp the park entry timestamp");
    let edited = runtime
        .update_work_item_fields(
            work.id.clone(),
            Some("rollout objective after edit".into()),
            None,
            None,
            None,
            None,
        )
        .await?;
    assert_eq!(
        edited.parked_at,
        Some(plan_stamp),
        "objective edits must not move the park entry timestamp"
    );
    assert_eq!(plan_stamp, parked.updated_at);
    let resumed = runtime
        .update_work_item_fields(
            work.id.clone(),
            None,
            Some(WorkItemPlanStatus::Ready),
            None,
            None,
            None,
        )
        .await?;
    assert_eq!(resumed.parked_at, None);

    let blocked = runtime
        .update_work_item_fields(
            work.id.clone(),
            None,
            None,
            None,
            None,
            Some(Some("waiting for CI".into())),
        )
        .await?;
    let block_stamp = blocked
        .parked_at
        .expect("setting blocked_by must stamp the park entry timestamp");
    assert_eq!(block_stamp, blocked.updated_at);
    let edited_blocked = runtime
        .update_work_item_fields(work.id.clone(), None, None, None, Some(Vec::new()), None)
        .await?;
    assert_eq!(
        edited_blocked.parked_at,
        Some(block_stamp),
        "todo edits must not move the park entry timestamp"
    );
    let waiting = runtime
        .update_work_item_fields(
            work.id.clone(),
            None,
            Some(WorkItemPlanStatus::NeedsInput),
            None,
            None,
            None,
        )
        .await?;
    assert_eq!(waiting.parked_at, Some(waiting.updated_at));
    let unblocked = runtime
        .update_work_item_fields(work.id.clone(), None, None, None, None, Some(None))
        .await?;
    assert_eq!(unblocked.blocked_by, None);
    assert_eq!(unblocked.parked_at, waiting.parked_at);

    for status in [WorkItemPlanStatus::Ready, WorkItemPlanStatus::NeedsInput] {
        let noted = runtime
            .update_work_item_fields(
                work.id.clone(),
                None,
                Some(status),
                None,
                None,
                Some(Some("waiting for CI".into())),
            )
            .await?;
        assert!(noted.parked_at.is_some());
        let picked = runtime
            .pick_work_item_with_reason_and_clear_blocker(
                work.id.clone(),
                Some("CI passed".into()),
                true,
            )
            .await?;
        let expected = match status {
            WorkItemPlanStatus::NeedsInput => noted.parked_at,
            _ => None,
        };
        let (_, reloaded) = runtime.pick_work_item(work.id.clone()).await?;
        for item in [picked.current_work_item, reloaded] {
            assert_eq!(item.blocked_by, None);
            assert_eq!(item.parked_at, expected);
        }
    }

    let initial = runtime
        .create_work_item(
            "initially parked".into(),
            Some(WorkItemPlanStatus::NeedsInput),
            None,
            Vec::new(),
        )
        .await?;
    assert_eq!(initial.parked_at, Some(initial.created_at));
    drop(runtime);
    host.shutdown().await?;
    Ok(())
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn legacy_supervised_child_resolves_supervisor_and_preserves_canonical_closed() -> Result<()> {
    use holon_domain::{
        AgentLifecycleAttachment, AgentSupervisionRecord, AgentSupervisionState, TaskKind,
        TaskRecord, TaskStatus,
    };

    let (_home, host) = test_host();
    let db = host.runtime_db();
    let root = append_public_identity(&host, "legacy-root");

    // SelfOwned with historical lineage stays Independent (never demoted).
    let self_owned = AgentIdentityRecord::new(
        "legacy-self-owned",
        AgentKind::Named,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    )
    .with_lineage_parent_agent_id(Some("legacy-root".into()));
    db.agent_identities().upsert(&self_owned)?;
    host.cache_agent_identity(&self_owned)?;

    // Legacy supervised child without canonical supervision row, backed by delegated task.
    let legacy_child = AgentIdentityRecord::new(
        "legacy-child",
        AgentKind::Child,
        AgentVisibility::Private,
        AgentOwnership::ParentSupervised,
        AgentProfilePreset::PrivateChild,
        Some("legacy-root".into()),
        Some("legacy-task-1".into()),
    )
    .with_lineage_parent_agent_id(Some("legacy-root".into()));
    db.agent_identities().upsert(&legacy_child)?;
    let make_child_task = |task_id: &str, owner: &str, child: &str| TaskRecord {
        id: task_id.into(),
        agent_id: owner.into(),
        kind: TaskKind::ActorInvocation,
        status: TaskStatus::Completed,
        created_at: root.updated_at,
        updated_at: root.updated_at,
        parent_message_id: None,
        work_item_id: None,
        summary: None,
        detail: Some(serde_json::json!({
            "created_new_subagent": true,
            "child_agent_id": child,
        })),
        recovery: None,
    };
    let legacy_task = make_child_task("legacy-task-1", "legacy-root", "legacy-child");
    db.tasks().upsert(&legacy_task)?;
    host.cache_agent_identity(&legacy_child)?;

    // Legacy child whose canonical supervision is explicitly Closed must NOT be resurrected.
    let closed_child = AgentIdentityRecord::new(
        "legacy-closed-child",
        AgentKind::Child,
        AgentVisibility::Private,
        AgentOwnership::ParentSupervised,
        AgentProfilePreset::PrivateChild,
        Some("legacy-root".into()),
        Some("legacy-task-closed".into()),
    )
    .with_lineage_parent_agent_id(Some("legacy-root".into()));
    db.agent_identities().upsert(&closed_child)?;
    let closed_task = make_child_task("legacy-task-closed", "legacy-root", "legacy-closed-child");
    db.tasks().upsert(&closed_task)?;
    db.agent_canonical_relations()
        .upsert_supervision(&AgentSupervisionRecord {
            supervision_id: "sup-closed".into(),
            supervisor_agent_id: "legacy-root".into(),
            child_agent_id: "legacy-closed-child".into(),
            delegated_from_work_item_id: None,
            delegated_from_task_id: Some("legacy-task-closed".into()),
            state: AgentSupervisionState::Closed,
            revision: 2,
            created_at: root.updated_at,
            updated_at: root.updated_at,
        })?;
    host.cache_agent_identity(&closed_child)?;

    // Orphan legacy child without task evidence keeps supervisor None without failing roster.
    let orphan_child = AgentIdentityRecord::new(
        "legacy-orphan-child",
        AgentKind::Child,
        AgentVisibility::Private,
        AgentOwnership::ParentSupervised,
        AgentProfilePreset::PrivateChild,
        Some("legacy-root".into()),
        Some("missing-task".into()),
    );
    db.agent_identities().upsert(&orphan_child)?;
    host.cache_agent_identity(&orphan_child)?;
    host.refresh_agent_list()?;

    let snapshot = host.agent_roster_snapshot()?;
    let self_entry = snapshot
        .agents
        .iter()
        .find(|entry| entry.agent.identity.agent_id == "legacy-self-owned")
        .unwrap();
    assert_eq!(
        self_entry.agent.roster.lifecycle_attachment,
        AgentLifecycleAttachment::Independent
    );
    assert_eq!(self_entry.agent.roster.direct_supervisor_agent_id, None);
    assert_eq!(self_entry.agent.roster.root_supervisor_agent_id, None);

    let root_entry = snapshot
        .agents
        .iter()
        .find(|entry| entry.agent.identity.agent_id == "legacy-root")
        .unwrap();
    assert_eq!(root_entry.agent.roster.folded_subagent_count, 1);

    let folded = host
        .subagent_list_page_scoped(db, "legacy-root", SubagentFilter::Folded, 20, None)?
        .unwrap();
    assert_eq!(folded.subagents.len(), 1);
    assert_eq!(folded.subagents[0].identity.agent_id, "legacy-child");
    assert_eq!(
        folded.subagents[0].direct_supervisor_agent_id.as_deref(),
        Some("legacy-root")
    );

    let list_root = host
        .list_agent_entries()
        .await?
        .into_iter()
        .find(|entry| entry.identity.agent_id == "legacy-root")
        .unwrap();
    assert_eq!(list_root.roster.folded_subagent_count, 1);
    host.shutdown().await?;
    Ok(())
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn cold_roster_uses_one_reader_and_does_not_decode_terminal_work() -> Result<()> {
    let (_home, host) = test_host();
    let db = host.runtime_db();
    let mut writer = rusqlite::Connection::open(db.path())?;
    for (start, end) in [(0, 30), (30, 100)] {
        for index in start..end {
            let id = format!("roster-member-{index:03}");
            append_public_identity(&host, &id);
            let mut state = AgentState::new(id);
            state.status = AgentStatus::Asleep;
            db.agent_states().upsert_for_fixture(&state)?;
        }
        let fixture = writer.transaction()?;
        for index in start..end {
            let id = format!("roster-member-{index:03}");
            let terminal = crate::types::WorkItemRecord::new(
                &id,
                "history",
                crate::types::WorkItemState::Completed,
            );
            fixture.execute(
                "WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i < 101)
                 INSERT INTO work_items (
                    work_item_id, agent_id, state, objective, revision, created_at, updated_at, payload_json
                 ) SELECT ?1 || '-' || i, ?1, 'completed', 'history', 1,
                      '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z',
                      json_set(?2, '$.id', ?1 || '-' || i)
                   FROM n",
                rusqlite::params![id, serde_json::to_string(&terminal)?],
            )?;
        }
        fixture.commit()?;
        let scoped = db.with_read_scope(crate::runtime_db::RuntimeDbReadScope::new(
            std::time::Instant::now() + Duration::from_secs(30),
        ));
        let before = scoped.reader_pool_stats_for_tests().checkout_attempts;
        let snapshot = host.agent_roster_snapshot_scoped(&scoped)?;
        assert_eq!(
            snapshot
                .agents
                .iter()
                .filter(|entry| entry.agent.identity.agent_id.starts_with("roster-member-"))
                .count(),
            end
        );
        assert_eq!(scoped.reader_pool_stats_for_tests().checkout_attempts - before, 1);
        let before = db.reader_pool_stats_for_tests().checkout_attempts;
        // Compare with the previous per-member posture path, not wall time.
        for entry in snapshot
            .agents
            .iter()
            .filter(|entry| entry.agent.identity.agent_id.starts_with("roster-member-"))
        {
            let id = &entry.agent.identity.agent_id;
            let mut state = AgentState::new(id);
            state.status = AgentStatus::Asleep;
            let legacy = crate::storage::RuntimeReadModels::borrowed_for_agent(db, id)?;
            assert_eq!(
                legacy.agent_posture_for_snapshot(&state)?,
                entry.agent.scheduling_posture
            );
        }
        let legacy_reads = db.reader_pool_stats_for_tests().checkout_attempts - before;
        assert!(legacy_reads > u64::try_from(end)?);
        eprintln!(
            "synthetic roster members={end} legacy_posture_checkouts={legacy_reads} batch_roster_checkouts=1"
        );
    }

    // Poison terminal payloads after comparing with the legacy path; a
    // successful roster proves they were never decoded.
    writer.execute(
        "UPDATE work_items SET payload_json = 'not-used-by-roster' WHERE state = 'completed'",
        [],
    )?;
    assert!(host.agent_roster_snapshot().is_ok());
    writer.execute(
        "UPDATE work_items SET state = 'open' WHERE work_item_id = 'roster-member-000-1'",
        [],
    )?;
    let error = host.agent_roster_snapshot().unwrap_err();
    assert!(error.to_string().contains("unreadable roster scheduling facts"));
    Ok(())
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn roster_work_and_workspace_reads_keep_the_anchor_view_after_concurrent_commit() -> Result<()> {
    let (_home, host) = test_host();
    let db = host.runtime_db();
    let id = "roster-concurrent";
    append_public_identity(&host, id);
    let mut state = AgentState::new(id);
    state.status = AgentStatus::Asleep;
    state.attached_workspaces.push("roster-workspace".into());
    db.agent_states().upsert_for_fixture(&state)?;
    let workspace = crate::types::WorkspaceEntry::new(
        "roster-workspace",
        db.path().with_file_name("before"),
        None,
    );
    db.workspace_entries().upsert(&workspace)?;

    db.read_agent_roster_snapshot(|tx, rows| {
        let row = rows.rows.iter().find(|row| row.agent_id == id).unwrap();
        assert_eq!(row.pending_input_count, 0);
        // A separate WAL writer commits new facts after the deferred reader
        // has captured anchors, before the fact queries on that same reader.
        let mut writer = rusqlite::Connection::open(db.path())?;
        let commit = writer.transaction()?;
        commit.execute(
            "INSERT INTO work_items (
               work_item_id, agent_id, state, objective, revision, created_at, updated_at, payload_json
             ) VALUES ('roster-new-work', ?1, 'open', 'new', 1,
                       '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', 'unreadable')",
            [id],
        )?;
        commit.execute("DELETE FROM workspace_entries WHERE workspace_id = 'roster-workspace'", [])?;
        commit.commit()?;

        let work = holon_storage::agent_registry::list::collect_roster_work_facts(tx, &[id])?;
        assert!(work[id].open_work_items.is_empty());
        let workspaces = holon_storage::workspace_context::workspace_entries_for_ids(
            tx,
            &["roster-workspace"].into_iter().collect(),
        )?;
        assert_eq!(workspaces.get("roster-workspace"), Some(&workspace));
        Ok(())
    })?;
    let error = host.agent_roster_snapshot().unwrap_err();
    assert!(error.to_string().contains("unreadable roster scheduling facts"));
    Ok(())
}

#[cfg(holon_lib_test_shard = "d")]
fn assert_cold_roster_matches_storage<'a>(
    observed: &OwnedAgentListRead,
    reference: impl IntoIterator<Item = &'a AgentListEntry>,
) {
    use crate::types::{AgentListObservation, AgentListObservationStatus};

    // These cold fixtures have no claimed owner or mutation publications.
    let mut reference = reference.into_iter();
    for entry in observed.iter() {
        let mut expected = reference.next().expect("extra roster member").clone();
        assert!(expected.observation.is_none());
        expected.observation = Some(AgentListObservation {
            identity_revision: 0,
            owner_epoch: 0,
            publication_generation: 0,
            status: AgentListObservationStatus::Current,
        });
        assert_eq!(&**entry, &expected);
    }
    assert!(reference.next().is_none(), "missing roster member");
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn scoped_host_snapshots_and_list_match_ordinary_reads_and_reject_cancelled_empty_reads() {
    let (_home, host) = test_host();
    append_public_identity(&host, "scoped-snapshot-agent");
    host.runtime_db()
        .agent_states()
        .upsert_for_fixture(&AgentState::new("scoped-snapshot-agent"))
        .unwrap();
    host.refresh_agent_list().unwrap();
    let scope = crate::runtime_db::RuntimeDbReadScope::new(
        std::time::Instant::now() + Duration::from_secs(30),
    );
    let scoped = host.runtime_db().with_read_scope(scope.clone());
    assert_eq!(
        host.agent_roster_snapshot().unwrap(),
        host.agent_roster_snapshot_scoped(&scoped).unwrap()
    );
    assert_eq!(
        host.agent_projection_snapshot("scoped-snapshot-agent")
            .unwrap(),
        host.agent_projection_snapshot_scoped("scoped-snapshot-agent", &scoped)
            .unwrap()
    );
    let observed = host.list_agent_entries().await.unwrap();
    let reference = host
        .list_agent_entries_for_parent_scoped(None, &scoped)
        .unwrap();
    assert_cold_roster_matches_storage(&observed, reference.iter().map(|entry| &**entry));
    assert!(host
        .agent_projection_snapshot_scoped("missing-agent", &scoped)
        .unwrap()
        .is_none());
    assert!(host
        .list_agent_entries_for_parent_scoped(Some("missing-parent"), &scoped)
        .unwrap()
        .is_empty());
    scope.cancel();
    for error in [
        host.agent_roster_snapshot_scoped(&scoped).unwrap_err(),
        host.agent_projection_snapshot_scoped("missing-agent", &scoped)
            .unwrap_err(),
        host.list_agent_entries_for_parent_scoped(Some("missing-parent"), &scoped)
            .unwrap_err(),
    ] {
        assert!(
            error.is::<crate::runtime_db::RuntimeDbRetryableError>(),
            "{error:#}"
        );
    }
    assert!(host.agent_roster_snapshot().is_ok());
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test(flavor = "current_thread")]
async fn scoped_loaded_lookup_times_out_without_falling_back_to_unloaded() {
    let (_home, host) = test_host();
    let agent_id = host.config().default_agent_id.clone();
    let _runtime = host.get_or_create_agent(&agent_id).await.unwrap();
    let held = host.inner.runtimes.write().await;
    let scoped = host
        .runtime_db()
        .with_read_scope(crate::runtime_db::RuntimeDbReadScope::new(
            std::time::Instant::now() + Duration::from_millis(50),
        ));
    let error = tokio::time::timeout(
        Duration::from_secs(5),
        host.try_get_loaded_runtime_scoped(&agent_id, &scoped),
    )
    .await
    .unwrap()
    .err()
    .expect("lock timeout must be an error, not unloaded None");
    assert!(
        error.is::<crate::runtime_db::RuntimeDbRetryableError>(),
        "{error:#}"
    );
    drop(held);
    let healthy = host
        .runtime_db()
        .with_read_scope(crate::runtime_db::RuntimeDbReadScope::new(
            std::time::Instant::now() + Duration::from_secs(30),
        ));
    assert!(host
        .try_get_loaded_runtime_scoped(&agent_id, &healthy)
        .await
        .unwrap()
        .is_some());
    assert!(host
        .try_get_loaded_runtime_scoped("missing-agent", &healthy)
        .await
        .unwrap()
        .is_none());
}

#[cfg(holon_lib_test_shard = "d")]
#[cfg(target_os = "linux")]
#[tokio::test]
async fn scoped_host_empty_reads_preserve_protection_failure_over_cancellation() {
    let (_home, host) = test_host();
    let scope = crate::runtime_db::RuntimeDbReadScope::new(
        std::time::Instant::now() + Duration::from_secs(30),
    );
    let scoped = host.runtime_db().with_read_scope(scope.clone());
    let mut wal = scoped.path().as_os_str().to_os_string();
    wal.push("-wal");
    std::fs::remove_file(std::path::PathBuf::from(wal)).unwrap();
    scope.cancel();
    let lookup_error = host
        .try_get_loaded_runtime_scoped("missing-agent", &scoped)
        .await
        .err()
        .expect("protection failure must not become unloaded None");
    for error in [
        host.agent_roster_snapshot_scoped(&scoped).unwrap_err(),
        host.agent_projection_snapshot_scoped("missing-agent", &scoped)
            .unwrap_err(),
        host.list_agent_entries_for_parent_scoped(Some("missing-parent"), &scoped)
            .unwrap_err(),
        lookup_error,
    ] {
        assert!(
            error.is::<crate::runtime_db::RuntimeDbProtectionError>(),
            "{error:#}"
        );
    }
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn list_agent_entries_serves_committed_postures_per_agent() {
    let (_home, host) = test_host();
    for agent_id in [
        "stopped-agent",
        "active-agent",
        "queued-agent",
        "waiting-agent",
    ] {
        append_public_identity(&host, agent_id);
    }
    let now = Utc::now();

    let mut stopped = AgentState::new("stopped-agent");
    stopped.status = AgentStatus::Stopped;
    host.runtime_db()
        .agent_states()
        .upsert_for_fixture(&stopped)
        .unwrap();

    let mut active = AgentState::new("active-agent");
    active.current_run_id = Some("run-1".into());
    host.runtime_db()
        .agent_states()
        .upsert_for_fixture(&active)
        .unwrap();

    host.runtime_db()
        .agent_states()
        .upsert_for_fixture(&AgentState::new("queued-agent"))
        .unwrap();
    host.runtime_db()
        .queue_entries()
        .upsert(&QueueEntryRecord {
            message_id: "message-1".into(),
            agent_id: "queued-agent".into(),
            priority: Priority::Normal,
            status: QueueEntryStatus::Queued,
            created_at: now,
            updated_at: now,
        })
        .unwrap();

    let wait_item = WorkItemRecord::new("waiting-agent", "waiting item", WorkItemState::Open);
    host.runtime_db()
        .work_items()
        .insert_new(&wait_item)
        .unwrap();
    let mut waiting = AgentState::new("waiting-agent");
    waiting.current_work_item_id = Some(wait_item.id.clone());
    host.runtime_db()
        .agent_states()
        .upsert_for_fixture(&waiting)
        .unwrap();
    host.runtime_db()
        .wait_conditions()
        .upsert(&WaitConditionRecord {
            id: "wait-1".into(),
            agent_id: "waiting-agent".into(),
            work_item_id: Some(wait_item.id.clone()),
            status: WaitConditionStatus::Active,
            kind: WaitConditionKind::Task,
            source: Some("task".into()),
            subject_ref: Some("task-7".into()),
            waiting_for: "task result".into(),
            wake_sources: Vec::new(),
            continuation: None,
            created_at: now,
            updated_at: now,
            expires_at: None,
            resolved_at: None,
            cancelled_at: None,
            turn_id: None,
            trigger_message_id: None,
            triggered_at: None,
        })
        .unwrap();

    host.refresh_agent_list().unwrap();
    let entries = host.list_agent_entries().await.unwrap();
    let by_id = entries
        .into_iter()
        .map(|entry| (entry.identity.agent_id.clone(), entry))
        .collect::<std::collections::HashMap<_, _>>();

    assert_eq!(
        by_id["stopped-agent"].scheduling_posture.posture,
        crate::types::AgentSchedulingPosture::Stopped
    );
    assert_eq!(
        by_id["active-agent"].scheduling_posture.posture,
        crate::types::AgentSchedulingPosture::ActiveTurn
    );
    assert_eq!(
        by_id["active-agent"].current_run_id.as_deref(),
        Some("run-1")
    );
    assert_eq!(
        by_id["queued-agent"].scheduling_posture.posture,
        crate::types::AgentSchedulingPosture::HasQueuedInput
    );
    let waiting_entry = &by_id["waiting-agent"];
    assert_eq!(
        waiting_entry.scheduling_posture.posture,
        crate::types::AgentSchedulingPosture::WaitingForTask
    );
    assert_eq!(
        waiting_entry.scheduling_posture.work_item_id.as_deref(),
        Some(wait_item.id.as_str())
    );
    assert_eq!(
        waiting_entry.scheduling_posture.task_id.as_deref(),
        Some("task-7")
    );
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn list_agent_entries_matches_per_agent_storage_projection() {
    let (_home, host) = test_host();
    let now = Utc::now();
    let mut identities = Vec::new();
    for agent_id in [
        "stopped-agent",
        "queued-agent",
        "waiting-agent",
        "fresh-agent",
    ] {
        identities.push(append_public_identity(&host, agent_id));
    }

    let mut stopped = AgentState::new("stopped-agent");
    stopped.status = AgentStatus::Stopped;
    host.runtime_db()
        .agent_states()
        .upsert_for_fixture(&stopped)
        .unwrap();
    host.runtime_db()
        .agent_states()
        .upsert_for_fixture(&AgentState::new("queued-agent"))
        .unwrap();
    host.runtime_db()
        .queue_entries()
        .upsert(&QueueEntryRecord {
            message_id: "message-2".into(),
            agent_id: "queued-agent".into(),
            priority: Priority::Normal,
            status: QueueEntryStatus::Queued,
            created_at: now,
            updated_at: now,
        })
        .unwrap();
    let wait_item = WorkItemRecord::new("waiting-agent", "waiting item", WorkItemState::Open);
    host.runtime_db()
        .work_items()
        .insert_new(&wait_item)
        .unwrap();
    let mut waiting = AgentState::new("waiting-agent");
    waiting.current_work_item_id = Some(wait_item.id.clone());
    host.runtime_db()
        .agent_states()
        .upsert_for_fixture(&waiting)
        .unwrap();

    drop(identities);
    host.refresh_agent_list().unwrap();
    let entries = host.list_agent_entries().await.unwrap();
    let mut reference = Vec::new();
    for identity in host.agent_identity_records().unwrap() {
        if identity.status == AgentRegistryStatus::Active
            && identity.visibility == AgentVisibility::Public
        {
            reference.push(host.agent_list_entry_from_storage(&identity).unwrap());
        }
    }
    reference.sort_by(|left, right| left.identity.agent_id.cmp(&right.identity.agent_id));
    assert_cold_roster_matches_storage(&entries, &reference);
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn list_agent_entries_never_starts_or_touches_runtimes() {
    let (_home, host) = test_host();
    append_public_identity(&host, "resident-agent");
    let runtime = host.get_or_create_agent("resident-agent").await.unwrap();
    runtime.wait_for_bootstrap().await.unwrap();

    let before = host.inner.runtimes.read().await.agents.len();
    assert!(before >= 1);
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    let entries = loop {
        match host.list_agent_entries().await {
            Ok(entries) => break entries,
            Err(error)
                if error.is::<crate::runtime_db::RuntimeDbRetryableError>()
                    && std::time::Instant::now() < deadline =>
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            Err(error) => panic!("{error:#}"),
        }
    };
    let after = host.inner.runtimes.read().await.agents.len();
    assert_eq!(before, after);
    assert!(entries
        .iter()
        .any(|entry| entry.identity.agent_id == "resident-agent"));
    let root = host
        .inner
        .mutation_owners
        .current_owner("resident-agent", runtime.instance_incarnation())
        .unwrap()
        .capture()
        .unwrap()
        .expect("bootstrapped runtime should have a published root");
    drop(runtime);
    host.unload_runtime("resident-agent").await;
    let entries = host.list_agent_entries().await.unwrap();
    assert!(entries
        .iter()
        .any(|entry| entry.identity.agent_id == "resident-agent"));
    assert!(!host.has_runtime_entry_for_fixture("resident-agent").await);
    assert_eq!(
        Arc::strong_count(&root),
        1,
        "only the test capture should retain the unloaded runtime's published root"
    );
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn unloaded_operator_agent_state_projection_reads_storage_without_starting_runtime() {
    let (_home, host) = test_host();
    let agent_id = host.config().default_agent_id.clone();
    let mut state = AgentState::new(&agent_id);
    state.status = AgentStatus::Asleep;
    host.runtime_db()
        .agent_states()
        .upsert_for_fixture(&state)
        .unwrap();

    assert!(host.inner.runtimes.read().await.agents.is_empty());
    assert!(!host
        .agent_data_dir(&agent_id)
        .join(".holon/state/agent.json")
        .exists());

    let projection = host
        .operator_agent_state_projection(&agent_id, 10, 10)
        .await
        .unwrap();

    assert_eq!(projection.source, AgentStateProjectionSource::Storage);
    assert_eq!(projection.agent.agent.status, AgentStatus::Asleep);
    assert!(host.inner.runtimes.read().await.agents.is_empty());
    assert!(!host
        .agent_data_dir(&agent_id)
        .join(".holon/state/agent.json")
        .exists());
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn loaded_operator_agent_state_projection_prefers_runtime() {
    let (_home, host) = test_host();
    let agent_id = host.config().default_agent_id.clone();
    host.default_runtime().await.unwrap();

    let projection = host
        .operator_agent_state_projection(&agent_id, 10, 10)
        .await
        .unwrap();

    assert_eq!(projection.source, AgentStateProjectionSource::Loaded);
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn external_ingress_stopped_gate_reads_agent_state_from_db_without_agent_json() {
    let home = tempdir().unwrap();
    write_test_model_config(home.path());
    let config = AppConfig::load_with_home(Some(home.path().to_path_buf())).unwrap();
    let runtime_db =
        RuntimeDb::open_and_migrate(config.runtime_db_path(), config.runtime_db_lock_path())
            .unwrap();
    let identity = AgentIdentityRecord::new(
        "release-bot",
        AgentKind::Named,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    runtime_db.agent_identities().upsert(&identity).unwrap();
    let mut state = AgentState::new("release-bot");
    state.status = AgentStatus::Stopped;
    runtime_db
        .agent_states()
        .upsert_for_fixture(&state)
        .unwrap();

    let host = RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("ok"))).unwrap();
    assert!(!host
        .agent_data_dir("release-bot")
        .join(".holon/state/agent.json")
        .exists());

    let error = match host
        .get_public_agent_for_external_ingress("release-bot")
        .await
    {
        Ok(_) => panic!("stopped DB agent state should reject external ingress"),
        Err(error) => error,
    };
    assert!(matches!(error, PublicAgentError::Stopped { .. }));
}

#[cfg(any(holon_lib_test_shard = "d", holon_lib_test_shard = "core-b"))]
#[tokio::test]
async fn default_runtime_materializes_default_agent_template() {
    let (_home, host) = test_host();
    let runtime = host.default_runtime().await.unwrap();
    let agent_home = host.agent_data_dir(&host.config().default_agent_id);

    assert!(agent_home.join("AGENTS.md").is_file());
    assert!(std::fs::read_to_string(agent_home.join("AGENTS.md"))
        .unwrap()
        .contains("Holon Default Agent"));
    assert!(std::fs::read_to_string(agent_home.join("AGENTS.md"))
        .unwrap()
        .contains("## Holon Agent Home"));
    assert!(!std::fs::read_to_string(agent_home.join("AGENTS.md"))
        .unwrap()
        .contains("## Supervised subagent cleanup"));
    assert!(agent_home.join("memory/self.md").is_file());
    assert!(agent_home.join("memory/operator.md").is_file());
    assert!(agent_home.join("notes").is_dir());
    assert!(agent_home.join("work").is_dir());
    assert!(agent_home.join("tmp").is_dir());
    assert!(agent_home.join("skills").is_dir());
    assert!(!agent_home.join(".holon/state/agent.json").exists());
    assert!(agent_home.join(".holon/ledger").is_dir());
    assert!(!agent_home.join("agent.json").exists());
    let provenance: crate::agent_template::TemplateProvenanceRecord = serde_json::from_slice(
        &std::fs::read(crate::agent_template::template_provenance_path(&agent_home)).unwrap(),
    )
    .unwrap();
    assert_eq!(
        provenance.selector.as_deref(),
        Some(crate::agent_template::DEFAULT_AGENT_TEMPLATE_ID)
    );
    assert_eq!(
        runtime.agent_summary().await.unwrap().identity.agent_id,
        host.config().default_agent_id
    );
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn apply_template_bootstrap_accepts_legacy_default_provenance_for_blank_desired() {
    let (_home, host) = test_host();
    let agent_id = "legacy-blank-agent";
    let agent_home = host.agent_data_dir(agent_id);
    std::fs::create_dir_all(&agent_home).unwrap();
    std::fs::write(agent_home.join("AGENTS.md"), "# legacy agent\n").unwrap();
    let legacy = crate::agent_template::TemplateProvenanceRecord {
        selector: Some(crate::agent_template::DEFAULT_AGENT_TEMPLATE_ID.to_string()),
        source: crate::agent_template::TemplateProvenanceSource::TemplateId {
            template_id: crate::agent_template::DEFAULT_AGENT_TEMPLATE_ID.to_string(),
            path: agent_home.join(".agents/agent_templates/holon-default"),
        },
        applied_at: chrono::Utc::now(),
        schema_version: None,
    };
    let provenance_path = crate::agent_template::template_provenance_path(&agent_home);
    std::fs::create_dir_all(provenance_path.parent().expect("provenance parent")).unwrap();
    std::fs::write(provenance_path, serde_json::to_vec_pretty(&legacy).unwrap()).unwrap();

    let bootstrap = AgentBootstrapRecord::new(
        agent_id,
        AgentBootstrapDesiredState {
            execution_driver: None,
            acp_model: None,
            template: None,
            catalog_agent_home: None,
            workspace: None,
            model_resolution: None,
            initial_message: None,
            default_initial_message: false,
            initial_response_language: None,
        },
    );
    host.apply_agent_template_bootstrap(&bootstrap)
        .await
        .expect("legacy holon-default provenance must not conflict with a blank bootstrap");
}

#[cfg(any(holon_lib_test_shard = "d", holon_lib_test_shard = "core-b"))]
#[tokio::test]
async fn default_runtime_does_not_overwrite_existing_default_agents_md() {
    let (_home, host) = test_host();
    let agent_home = host.agent_data_dir(&host.config().default_agent_id);
    std::fs::create_dir_all(&agent_home).unwrap();
    std::fs::write(agent_home.join("AGENTS.md"), "custom default").unwrap();

    let _runtime = host.default_runtime().await.unwrap();

    assert_eq!(
        std::fs::read_to_string(agent_home.join("AGENTS.md")).unwrap(),
        "custom default"
    );
}

#[cfg(holon_lib_test_shard = "d")]
#[test]
fn agent_data_dir_uses_agents_directory_without_sessions_compat() {
    let (_home, host) = test_host();
    let legacy = host
        .config()
        .data_dir
        .join("sessions")
        .join(&host.config().default_agent_id);
    std::fs::create_dir_all(&legacy).unwrap();

    assert_eq!(
        host.agent_data_dir(&host.config().default_agent_id),
        host.config()
            .data_dir
            .join("agents")
            .join(&host.config().default_agent_id)
    );
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn creation_audit_rejects_foreign_incarnation_without_activating_or_appending() {
    for template in [None, Some("missing-creation-audit-template")] {
        let (_home, host) = test_host();
        let created = host
            .create_public_named_agent_with_name(
                "audit-scope",
                template,
                None,
                None,
                None,
                AgentBootstrapExecution::Inline,
                false,
            )
            .await
            .unwrap();
        let loaded = host.has_runtime_entry_for_fixture("audit-scope").await;
        assert_eq!(loaded, template.is_none());
        let event = crate::types::AuditEvent::legacy(
            "agent_created",
            serde_json::json!({"receipt_id": created.receipt.receipt_id}),
        );
        assert!(host
            .append_agent_creation_audit(
                "audit-scope",
                created.identity.incarnation + 1,
                event.clone(),
            )
            .await
            .is_err());
        assert!(!host
            .runtime_db()
            .audit_events()
            .has_event_by_id(&event.id)
            .unwrap());
        assert_eq!(
            host.has_runtime_entry_for_fixture("audit-scope").await,
            loaded
        );
        host.append_agent_creation_audit(
            "audit-scope",
            created.identity.incarnation,
            event.clone(),
        )
        .await
        .unwrap();
        assert!(host
            .runtime_db()
            .audit_events()
            .has_event_by_id(&event.id)
            .unwrap());
        assert_eq!(
            host.has_runtime_entry_for_fixture("audit-scope").await,
            loaded
        );
    }
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn public_named_create_returns_receipt_and_allows_duplicate_display_names() {
    let (_home, host) = test_host();

    let created = host
        .create_public_named_agent_with_name(
            "receipt-bot",
            None,
            None,
            None,
            Some("Receipt Bot"),
            AgentBootstrapExecution::Inline,
            false,
        )
        .await
        .unwrap();
    assert_eq!(created.identity.agent_id, "receipt-bot");
    assert_eq!(created.identity.name.as_deref(), Some("Receipt Bot"));
    assert_eq!(created.receipt.name.as_deref(), Some("Receipt Bot"));
    assert_eq!(created.receipt.display_name, "Receipt Bot");
    assert_eq!(created.receipt.agent_id, "receipt-bot");
    assert_eq!(created.receipt.stage, AgentCreateStage::Bootstrapped);
    assert_eq!(created.receipt.lifecycle, AgentRegistryStatus::Active);
    assert!(created.receipt.created);
    assert!(!created.receipt.receipt_id.is_empty());

    let detail = host.public_agent_detail("receipt-bot").unwrap();
    assert_eq!(detail.display_name, "Receipt Bot");
    assert_eq!(detail.name.as_deref(), Some("Receipt Bot"));

    let renamed = host
        .rename_agent("receipt-bot", "Receipt Worker", "test-operator", None)
        .await
        .unwrap();
    assert_eq!(renamed.identity.agent_id, "receipt-bot");
    assert_eq!(renamed.name.as_deref(), Some("Receipt Worker"));
    assert_eq!(renamed.display_name, "Receipt Worker");
    assert_eq!(
        host.agent_identity_record("receipt-bot")
            .unwrap()
            .unwrap()
            .name
            .as_deref(),
        Some("Receipt Worker")
    );

    // Display names are labels, not identity: duplicates (including
    // case-folded equivalents) no longer conflict (#5180).
    host.create_public_named_agent_with_name(
        "other-receipt-bot",
        None,
        None,
        None,
        Some("Receipt Worker"),
        AgentBootstrapExecution::Inline,
        false,
    )
    .await
    .unwrap();
    host.create_public_named_agent_with_name(
        "unicode-name",
        None,
        None,
        None,
        Some("Straße"),
        AgentBootstrapExecution::Inline,
        false,
    )
    .await
    .unwrap();

    host.create_public_named_agent_with_name(
        "other-unicode-name",
        None,
        None,
        None,
        Some("STRASSE"),
        AgentBootstrapExecution::Inline,
        false,
    )
    .await
    .unwrap();

    let error = host
        .create_public_named_agent("receipt-bot", None, None, None)
        .await
        .expect_err("duplicate public named creation must fail closed");
    let tool_error = crate::tool::tool_error_from_anyhow(&error);
    assert_eq!(tool_error.kind, "already_exists");
    assert_eq!(
        tool_error.domain,
        Some(crate::runtime_error::RuntimeErrorDomain::Conflict)
    );
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn concurrent_public_named_create_has_one_core_commit_winner() {
    let (_home, host) = test_host();
    let left_host = host.clone();
    let right_host = host.clone();
    let (left, right) = tokio::join!(
        left_host.create_public_named_agent("create-race", None, None, None),
        right_host.create_public_named_agent("create-race", None, None, None)
    );

    let successes = usize::from(left.is_ok()) + usize::from(right.is_ok());
    assert_eq!(successes, 1);
    let error = left.err().or_else(|| right.err()).unwrap();
    let tool_error = crate::tool::tool_error_from_anyhow(&error);
    assert_eq!(tool_error.kind, "already_exists");
    assert_eq!(
        tool_error.domain,
        Some(crate::runtime_error::RuntimeErrorDomain::Conflict)
    );
    let bootstrap = host
        .runtime_db()
        .agent_bootstraps()
        .latest("create-race")
        .unwrap()
        .unwrap();
    assert_eq!(bootstrap.summary().status, AgentBootstrapStatus::Ready);
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn deleted_public_agent_detail_retains_name_and_rename_is_rejected() {
    let (_home, host) = test_host();
    let _created = host
        .create_public_named_agent_with_name(
            "delete-named",
            None,
            None,
            None,
            Some("Retained Name"),
            AgentBootstrapExecution::Inline,
            false,
        )
        .await
        .unwrap();

    let (_identity, job, created_deletion) = host
        .begin_public_agent_deletion("delete-named", false, "test-operator")
        .await
        .unwrap();
    assert!(created_deletion);

    let deleting_detail = host.public_agent_detail("delete-named").unwrap();
    assert_eq!(deleting_detail.name.as_deref(), Some("Retained Name"));
    assert_eq!(deleting_detail.display_name, "Retained Name");
    assert!(deleting_detail.deletion.is_some());

    let rename_error = host
        .rename_agent("delete-named", "New Name", "test-operator", None)
        .await
        .expect_err("deleting agent must not be renamed");
    assert!(matches!(
        rename_error,
        PublicAgentError::Deleting { ref agent_id } if agent_id == "delete-named"
    ));
    let repair_error = host
        .repair_public_agent("delete-named")
        .await
        .expect_err("deleting agent must not accept bootstrap repair");
    assert!(matches!(
        repair_error,
        PublicAgentError::Deleting { ref agent_id } if agent_id == "delete-named"
    ));

    host.execute_deletion_job(job).await.unwrap();
    let deleted_detail = host.public_agent_detail("delete-named").unwrap();
    assert_eq!(deleted_detail.name.as_deref(), Some("Retained Name"));
    assert_eq!(deleted_detail.display_name, "Retained Name");
    assert!(matches!(
        deleted_detail.identity.status,
        AgentRegistryStatus::Deleted
    ));

    let rename_error = host
        .rename_agent("delete-named", "New Name", "test-operator", None)
        .await
        .expect_err("deleted agent must not be renamed");
    assert!(matches!(
        rename_error,
        PublicAgentError::Deleted { ref agent_id } if agent_id == "delete-named"
    ));

    let reused = host
        .create_public_named_agent_with_name(
            "reused-display-label",
            None,
            None,
            None,
            Some("Retained Name"),
            AgentBootstrapExecution::Inline,
            false,
        )
        .await
        .unwrap();
    assert_eq!(reused.identity.name.as_deref(), Some("Retained Name"));
    assert_ne!(reused.identity.agent_id, deleted_detail.identity.agent_id);
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn agent_face_create_reincarnates_fully_deleted_agent_id() {
    let (_home, host) = test_host();
    let parent = host.default_runtime().await.unwrap();

    let created = parent
        .agent_creation_service()
        .create(CreateAgentRequest {
            execution_driver: None,
            acp_model: None,
            agent_id: "reborn-tool".into(),
            name: Some("First Incarnation".into()),
            template: None,
            initial_message: None,
            authority_class: AuthorityClass::OperatorInstruction,
            model_resolution: None,
            lineage_parent_agent_id: None,
            inherit_parent_runtime: false,
        })
        .await
        .unwrap();
    assert!(created.receipt.created);
    assert_eq!(created.identity.incarnation, 1);

    let (_identity, job, created_deletion) = host
        .begin_public_agent_deletion("reborn-tool", false, "test-operator")
        .await
        .unwrap();
    assert!(created_deletion);
    host.execute_deletion_job(job).await.unwrap();
    assert!(matches!(
        host.public_agent_detail("reborn-tool")
            .unwrap()
            .identity
            .status,
        AgentRegistryStatus::Deleted
    ));

    // While the deletion job is still pending (not executed), create
    // must fail closed with the typed deletion_incomplete error. Drive
    // this on a second agent whose job is never executed.
    host.create_public_named_agent_with_name(
        "reborn-pending",
        None,
        None,
        None,
        None,
        AgentBootstrapExecution::Inline,
        false,
    )
    .await
    .unwrap();
    host.begin_public_agent_deletion("reborn-pending", false, "test-operator")
        .await
        .unwrap();
    let pending_error = parent
        .agent_creation_service()
        .create(CreateAgentRequest {
            execution_driver: None,
            acp_model: None,
            agent_id: "reborn-pending".into(),
            name: None,
            template: None,
            initial_message: None,
            authority_class: AuthorityClass::OperatorInstruction,
            model_resolution: None,
            lineage_parent_agent_id: None,
            inherit_parent_runtime: false,
        })
        .await
        .expect_err("create must fail closed while deletion is incomplete");
    assert!(
        pending_error.to_string().contains("deletion_incomplete"),
        "unexpected error: {pending_error:#}"
    );

    // The released id creates a brand-new incarnation.
    let recreated = parent
        .agent_creation_service()
        .create(CreateAgentRequest {
            execution_driver: None,
            acp_model: None,
            agent_id: "reborn-tool".into(),
            name: Some("Second Incarnation".into()),
            template: None,
            initial_message: None,
            authority_class: AuthorityClass::OperatorInstruction,
            model_resolution: None,
            lineage_parent_agent_id: None,
            inherit_parent_runtime: false,
        })
        .await
        .unwrap();
    assert!(recreated.receipt.created);
    assert_eq!(recreated.identity.incarnation, 2);
    assert_eq!(
        recreated.identity.name.as_deref(),
        Some("Second Incarnation")
    );
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn spawn_public_named_rejects_existing_agent_without_side_effects() {
    let fixture = provider_test_config(Some("dummy-token"));
    let host = RuntimeHost::new(fixture.config).unwrap();
    let parent = host.default_runtime().await.unwrap();
    parent
        .set_model_override(
            ModelRouteRef::parse_compatible("anthropic/claude-haiku-4-5").unwrap(),
            None,
        )
        .await
        .unwrap();

    host.create_named_agent("release-bot", None).await.unwrap();
    let named = host.get_public_agent("release-bot").await.unwrap();
    let before = named.agent_summary().await.unwrap();
    assert!(before.agent.model_override.is_none());

    let error = host
        .spawn_public_named_agent(
            parent,
            "release-bot",
            Some("continue release work".into()),
            AuthorityClass::OperatorInstruction,
            None,
            inherited_model_resolution("anthropic", "claude-sonnet-4-6"),
        )
        .await
        .expect_err("public named spawn must not reuse an existing agent");

    let after = named.agent_summary().await.unwrap();
    assert!(
        after.agent.model_override.is_none(),
        "existing public named agent should keep its own runtime state"
    );
    let tool_error = crate::tool::tool_error_from_anyhow(&error);
    assert_eq!(tool_error.kind, "already_exists");
    assert_eq!(
        tool_error.details,
        Some(json!({
            "agent_id": "release-bot",
            "preset": AgentProfilePreset::PublicNamed,
        }))
    );
    assert!(
        named.storage().read_recent_messages(10).unwrap().is_empty(),
        "duplicate creation must not inject a follow-up message"
    );
}

#[cfg(holon_lib_test_shard = "d")]
/// Await reconciliation convergence for an `agent_summary()` read instead
/// of racing the production observer publication bound (issue #4015).
async fn agent_summary_settled(runtime: &RuntimeHandle) -> crate::runtime::OwnedAgentSummaryRead {
    let settled = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match runtime.agent_summary().await {
                Ok(summary) => break Ok(summary),
                Err(error) if error.is::<crate::runtime_db::RuntimeDbRetryableError>() => {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                Err(error) => break Err(error),
            }
        }
    })
    .await
    .expect("agent summary read should settle within the test-local window");
    settled.expect("non-retryable agent summary read error")
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn spawn_public_named_rejects_existing_default_agent_without_side_effects() {
    let fixture = provider_test_config(Some("dummy-token"));
    let host = RuntimeHost::new(fixture.config).unwrap();
    let parent = host.default_runtime().await.unwrap();
    let before = agent_summary_settled(&parent).await;
    assert!(before.agent.model_override.is_none());

    let error = host
        .spawn_public_named_agent(
            parent.clone(),
            &host.config().default_agent_id,
            Some("do not inject this".into()),
            AuthorityClass::OperatorInstruction,
            None,
            inherited_model_resolution("anthropic", "claude-sonnet-4-6"),
        )
        .await
        .expect_err("public named spawn must not reuse the default agent");

    let after = agent_summary_settled(&parent).await;
    assert!(after.agent.model_override.is_none());
    let tool_error = crate::tool::tool_error_from_anyhow(&error);
    assert_eq!(tool_error.kind, "already_exists");
    assert_eq!(
        tool_error.details,
        Some(json!({
            "agent_id": host.config().default_agent_id,
            "preset": AgentProfilePreset::PublicNamed,
        }))
    );
    assert!(
        parent
            .storage()
            .read_recent_messages(10)
            .unwrap()
            .is_empty(),
        "duplicate creation must not inject a follow-up message into the default agent"
    );
}
