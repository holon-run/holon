#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn daemon_indexer_work_gap_observes_cancellation() {
    let (_home, host) = test_host();
    host.inner.daemon_indexer_token.cancel();

    let cancelled = tokio::time::timeout(
        Duration::from_millis(50),
        host.wait_daemon_indexer_work_gap(),
    )
    .await
    .expect("cancelled work gap must return promptly");

    assert!(cancelled);
}

#[cfg(holon_lib_test_shard = "d")]
#[test]
fn memory_indexer_active_gate_allows_private_children_and_fails_closed() {
    let (_home, host) = test_host();
    let mut child = AgentIdentityRecord::new(
        "index-active-private-child",
        AgentKind::Child,
        AgentVisibility::Private,
        AgentOwnership::ParentSupervised,
        AgentProfilePreset::PrivateChild,
        Some(host.config().default_agent_id.clone()),
        Some("task-index-child".into()),
    );
    host.append_agent_identity(&child).unwrap();
    host.runtime_db().agent_identities().upsert(&child).unwrap();
    assert_eq!(
        host.memory_indexer_agent_status(&child.agent_id).unwrap(),
        Some(AgentRegistryStatus::Active)
    );

    child.status = AgentRegistryStatus::Deleting;
    child.revision = child.revision.saturating_add(1);
    child.updated_at += chrono::Duration::nanoseconds(1);
    host.append_agent_identity(&child).unwrap();
    host.runtime_db().agent_identities().upsert(&child).unwrap();
    assert_eq!(
        host.memory_indexer_agent_status(&child.agent_id).unwrap(),
        Some(AgentRegistryStatus::Deleting)
    );
    assert_eq!(
        host.memory_indexer_agent_status("unknown-agent").unwrap(),
        None
    );

    let corrupt = AgentIdentityRecord::new(
        "index-corrupt-identity",
        AgentKind::Named,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    host.runtime_db()
        .agent_identities()
        .upsert(&corrupt)
        .unwrap();
    host.runtime_db()
        .connection()
        .unwrap()
        .execute(
            "UPDATE agent_identities SET payload_json = '{' WHERE agent_id = ?1",
            [&corrupt.agent_id],
        )
        .unwrap();
    assert!(host.memory_indexer_agent_status(&corrupt.agent_id).is_err());
}

async fn wait_for_config_reload(
    host: &RuntimeHost,
    predicate: impl Fn(&ConfigReloadStatus) -> bool,
) -> ConfigReloadStatus {
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let status = host.config_reload_status();
            if predicate(&status) {
                return status;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("config reload status")
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn config_reload_coordinator_converges_to_latest_scheduled_generation() {
    let (_home, host) = test_host();

    assert_eq!(host.schedule_config_reload().unwrap(), 1);
    assert_eq!(host.schedule_config_reload().unwrap(), 2);
    assert_eq!(host.schedule_config_reload().unwrap(), 3);

    let status = wait_for_config_reload(&host, |status| status.completed_generation == 3).await;
    assert_eq!(status.requested_generation, 3);
    assert_eq!(status.state, ConfigReloadState::Completed);
    assert_eq!(status.last_error, None);

    host.shutdown().await.unwrap();
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn config_reload_coordinator_recovers_after_a_failed_generation() {
    let (home, host) = test_host();
    fs::write(home.path().join("config.json"), "{not-json").unwrap();

    assert_eq!(host.schedule_config_reload().unwrap(), 1);
    let failed =
        wait_for_config_reload(&host, |status| status.state == ConfigReloadState::Failed).await;
    assert_eq!(failed.requested_generation, 1);
    assert_eq!(failed.completed_generation, 0);
    assert!(failed.last_error.is_some());

    write_test_model_config(home.path());
    assert_eq!(host.schedule_config_reload().unwrap(), 2);
    let recovered = wait_for_config_reload(&host, |status| status.completed_generation == 2).await;
    assert_eq!(recovered.state, ConfigReloadState::Completed);
    assert_eq!(recovered.last_error, None);

    host.shutdown().await.unwrap();
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn bootstrap_provider_is_cleared_before_post_onboarding_runtime_creation() {
    let _env_lock = crate::test_env::lock_env();
    let original_bootstrap = std::env::var_os("HOLON_BOOTSTRAP");
    let original_openai_key = std::env::var_os("OPENAI_API_KEY");
    std::env::set_var("HOLON_BOOTSTRAP", "1");
    std::env::remove_var("OPENAI_API_KEY");

    let home = tempdir().unwrap();
    write_test_model_config(home.path());
    let mut config = AppConfig::load_with_home(Some(home.path().to_path_buf())).unwrap();
    config.user_home_dir = Some(home.path().to_path_buf());
    let host = RuntimeHost::new(config).unwrap();
    let bootstrap_runtime = host.default_runtime().await.unwrap();

    std::env::set_var("OPENAI_API_KEY", "test-key");
    assert_eq!(host.schedule_config_reload().unwrap(), 1);
    let status = wait_for_config_reload(&host, |status| status.completed_generation == 1).await;
    assert_eq!(status.state, ConfigReloadState::Completed);
    assert!(!host.inner.bootstrap_provider_active.load(Ordering::Acquire));
    assert!(host
        .inner
        .static_provider
        .lock()
        .expect("static provider lock poisoned")
        .is_none());
    assert!(bootstrap_runtime.has_provider_reconfig());

    host.create_named_agent("post-onboarding-runtime", None)
        .await
        .unwrap();
    let runtime = host
        .activate_agent(
            "post-onboarding-runtime",
            RuntimeActivationReason::OperatorControl,
        )
        .await
        .unwrap();
    assert!(runtime.has_provider_reconfig());

    host.shutdown().await.unwrap();
    match original_bootstrap {
        Some(value) => std::env::set_var("HOLON_BOOTSTRAP", value),
        None => std::env::remove_var("HOLON_BOOTSTRAP"),
    }
    match original_openai_key {
        Some(value) => std::env::set_var("OPENAI_API_KEY", value),
        None => std::env::remove_var("OPENAI_API_KEY"),
    }
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn startup_recovery_defers_bootstrap_blocked_candidates_until_provider_ready() {
    let _env_lock = crate::test_env::lock_env();
    let original_bootstrap = std::env::var_os("HOLON_BOOTSTRAP");
    let original_openai_key = std::env::var_os("OPENAI_API_KEY");
    std::env::set_var("HOLON_BOOTSTRAP", "1");
    std::env::remove_var("OPENAI_API_KEY");

    let home = tempdir().unwrap();
    write_test_model_config(home.path());
    let mut config = AppConfig::load_with_home(Some(home.path().to_path_buf())).unwrap();
    config.user_home_dir = Some(home.path().to_path_buf());

    // Seed a non-default agent whose active timer makes it a startup
    // recovery candidate on the next boot.
    let seeded =
        RuntimeHost::new_with_provider(config.clone(), Arc::new(StubProvider::new("done")))
            .unwrap();
    seeded.ensure_default_agent_identity().unwrap();
    seeded
        .create_named_agent("deferred-recovery", None)
        .await
        .unwrap();
    let runtime = seeded
        .activate_agent("deferred-recovery", RuntimeActivationReason::AgentLifecycle)
        .await
        .unwrap();
    runtime.schedule_timer(60_000, None, None).await.unwrap();
    seeded.shutdown().await.unwrap();
    drop(seeded);

    // A credential-free bootstrap home must recover without the serve
    // listener that browser onboarding needs.
    let host = RuntimeHost::new(config).unwrap();
    assert!(host.bootstrap_mode_active());
    let (_recovered, dispatch) = tokio::time::timeout(
        Duration::from_secs(3),
        host.recover_startup_deferred_observed(&crate::startup::StartupObservation::new()),
    )
    .await
    .expect("startup recovery must not wait for browser onboarding")
    .unwrap();
    assert!(
        host.try_get_loaded_runtime("deferred-recovery")
            .await
            .is_none(),
        "bootstrap mode must defer the candidate instead of activating it"
    );

    // Releasing the bootstrap provider is what onboarding completion does
    // once the listener is serving. The deferred candidate must resume.
    host.inner
        .bootstrap_provider_active
        .store(false, Ordering::Release);
    *host
        .inner
        .static_provider
        .lock()
        .expect("static provider lock poisoned") = Some(Arc::new(StubProvider::new("done")));
    host.inner.bootstrap_ready_notify.notify_waiters();
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if host
                .try_get_loaded_runtime("deferred-recovery")
                .await
                .is_some()
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("deferred candidate must activate after the provider is published");

    drop(dispatch);
    host.shutdown().await.unwrap();
    match original_bootstrap {
        Some(value) => std::env::set_var("HOLON_BOOTSTRAP", value),
        None => std::env::remove_var("HOLON_BOOTSTRAP"),
    }
    match original_openai_key {
        Some(value) => std::env::set_var("OPENAI_API_KEY", value),
        None => std::env::remove_var("OPENAI_API_KEY"),
    }
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn active_runtime_activation_does_not_wait_for_bootstrap_handoff_lock() {
    let (_home, host) = test_host();
    let default_agent_id = host.config().default_agent_id.clone();
    host.default_runtime().await.unwrap();
    let handoff_guard = host.inner.bootstrap_handoff_lock.lock().await;

    let activation = tokio::time::timeout(
        Duration::from_millis(100),
        host.activate_agent(&default_agent_id, RuntimeActivationReason::OperatorControl),
    )
    .await
    .expect("active runtime activation should use the unlocked fast path");
    activation.unwrap();

    drop(handoff_guard);
    host.shutdown().await.unwrap();
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn runtime_creation_waits_for_bootstrap_handoff_during_reload() {
    let _env_lock = crate::test_env::lock_env();
    let original_bootstrap = std::env::var_os("HOLON_BOOTSTRAP");
    let original_openai_key = std::env::var_os("OPENAI_API_KEY");
    std::env::set_var("HOLON_BOOTSTRAP", "1");
    std::env::remove_var("OPENAI_API_KEY");

    let home = tempdir().unwrap();
    write_test_model_config(home.path());
    let mut config = AppConfig::load_with_home(Some(home.path().to_path_buf())).unwrap();
    config.user_home_dir = Some(home.path().to_path_buf());
    let host = RuntimeHost::new(config).unwrap();
    host.default_runtime().await.unwrap();
    host.ensure_named_agent(
        "reload-race-named-runtime",
        None,
        NamedAgentExistingBehavior::Reuse,
        None,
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
    )
    .await
    .unwrap();

    std::env::set_var("OPENAI_API_KEY", "test-key");
    let handoff_guard = host.inner.bootstrap_handoff_lock.lock().await;
    assert_eq!(host.schedule_config_reload().unwrap(), 1);
    wait_for_config_reload(&host, |status| status.state == ConfigReloadState::Applying).await;

    let named_activation = {
        let host = host.clone();
        tokio::spawn(async move {
            host.activate_agent(
                "reload-race-named-runtime",
                RuntimeActivationReason::OperatorControl,
            )
            .await
        })
    };
    let temporary_creation = {
        let host = host.clone();
        tokio::spawn(async move { host.spawn_temporary_runtime("run").await })
    };
    let mut temporary_creation = temporary_creation;
    assert!(
        tokio::time::timeout(Duration::from_millis(100), &mut temporary_creation)
            .await
            .is_err(),
        "temporary runtime creation must remain behind the handoff guard"
    );

    drop(handoff_guard);
    let status = wait_for_config_reload(&host, |status| status.completed_generation == 1).await;
    assert_eq!(status.state, ConfigReloadState::Completed);
    let (_, temporary_runtime, temporary_task) = temporary_creation.await.unwrap().unwrap();
    let named_runtime = named_activation.await.unwrap().unwrap();
    assert!(temporary_runtime.has_provider_reconfig());
    assert!(named_runtime.has_provider_reconfig());
    temporary_task.abort();

    host.shutdown().await.unwrap();
    match original_bootstrap {
        Some(value) => std::env::set_var("HOLON_BOOTSTRAP", value),
        None => std::env::remove_var("HOLON_BOOTSTRAP"),
    }
    match original_openai_key {
        Some(value) => std::env::set_var("OPENAI_API_KEY", value),
        None => std::env::remove_var("OPENAI_API_KEY"),
    }
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn config_reload_coordinator_rejects_scheduling_after_shutdown() {
    let (_home, host) = test_host();
    host.shutdown().await.unwrap();

    let error = host.schedule_config_reload().unwrap_err();
    assert!(error.to_string().contains("shutting down"));
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn debug_prompt_preview_is_storage_only_and_leaves_queued_input_unchanged() {
    let (_home, host) = test_host();
    let agent_id = host.config().default_agent_id.clone();
    let storage = AppStorage::new_for_agent(
        host.agent_data_dir(&agent_id),
        agent_id.clone(),
        host.runtime_db().clone(),
    )
    .expect("storage");
    let mut message = MessageEnvelope::new(
        &agent_id,
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "queued user input".into(),
        },
    );
    message.turn_id = Some("turn_queued".into());
    storage.append_message(&message).unwrap();
    storage
        .append_queue_entry(&QueueEntryRecord {
            message_id: message.id.clone(),
            agent_id: agent_id.clone(),
            priority: message.priority.clone(),
            status: QueueEntryStatus::Queued,
            created_at: message.created_at,
            updated_at: Utc::now(),
        })
        .unwrap();

    let prompt = host
        .preview_agent_prompt(
            &agent_id,
            "inspect prompt".into(),
            AuthorityClass::OperatorInstruction,
        )
        .await
        .unwrap();

    assert!(prompt.render_dump().contains("inspect prompt"));
    assert!(host.inner.runtimes.read().await.agents.is_empty());
    assert_eq!(storage.read_agent().unwrap(), None);
    let entries = storage.latest_queue_entries().unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].message_id, message.id);
    assert_eq!(entries[0].status, QueueEntryStatus::Queued);
}

async fn assert_runtime_prompt_uses_configured_user_home(
    mut config: AppConfig,
    static_provider: bool,
) {
    let user_home = tempdir().unwrap();
    let user_agents_dir = user_home.path().join(".agents");
    fs::create_dir_all(&user_agents_dir).unwrap();
    let user_agents_md = user_agents_dir.join("AGENTS.md");
    fs::write(&user_agents_md, "configured user-global marker").unwrap();
    assert_ne!(config.home_dir, user_home.path());
    config.user_home_dir = Some(user_home.path().to_path_buf());

    let host = if static_provider {
        RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("done"))).unwrap()
    } else {
        RuntimeHost::new(config).unwrap()
    };
    let runtime = host.default_runtime().await.unwrap();
    let prompt = runtime
        .preview_prompt(
            "inspect configured user guidance".into(),
            AuthorityClass::OperatorInstruction,
        )
        .await
        .unwrap();

    assert_eq!(
        prompt.loaded_agents_md.user_global_status,
        crate::types::AgentsMdLoadStatus::Loaded
    );
    assert_eq!(
        prompt
            .loaded_agents_md
            .user_global_source
            .as_ref()
            .map(|source| source.path.as_path()),
        Some(user_agents_md.as_path())
    );
    assert!(prompt
        .system_sections
        .iter()
        .any(|section| section.name == "user_global_agents_md"
            && section.content.contains("configured user-global marker")));

    host.unload_runtime(&host.config().default_agent_id).await;
    let recovered = host.default_runtime().await.unwrap();
    let recovered_prompt = recovered
        .preview_prompt(
            "inspect recovered user guidance".into(),
            AuthorityClass::OperatorInstruction,
        )
        .await
        .unwrap();
    assert_eq!(
        recovered_prompt
            .loaded_agents_md
            .user_global_source
            .as_ref()
            .map(|source| source.path.as_path()),
        Some(user_agents_md.as_path())
    );

    host.create_named_agent("configured-home-named", None)
        .await
        .unwrap();
    let named = host
        .get_public_agent("configured-home-named")
        .await
        .unwrap();
    let named_prompt = named
        .preview_prompt(
            "inspect named agent user guidance".into(),
            AuthorityClass::OperatorInstruction,
        )
        .await
        .unwrap();
    assert_eq!(
        named_prompt
            .loaded_agents_md
            .user_global_source
            .as_ref()
            .map(|source| source.path.as_path()),
        Some(user_agents_md.as_path())
    );

    let parent_state = recovered.agent_state().await.unwrap();
    let task = test_child_supervision_task(&parent_state.id, "configured-home-task");
    host.runtime_db().tasks().upsert(&task).unwrap();
    let child_identity = host
        .create_child_identity(
            &parent_state.id,
            &task,
            None,
            None,
            recovered.agent_home().as_path(),
        )
        .await
        .unwrap();
    let child = host
        .get_or_create_agent(&child_identity.agent_id)
        .await
        .unwrap();
    let child_prompt = child
        .preview_prompt(
            "inspect private child user guidance".into(),
            AuthorityClass::OperatorInstruction,
        )
        .await
        .unwrap();
    assert_eq!(
        child_prompt
            .loaded_agents_md
            .user_global_source
            .as_ref()
            .map(|source| source.path.as_path()),
        Some(user_agents_md.as_path())
    );
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn static_runtime_prompt_uses_configured_user_home() {
    let fixture = provider_test_config(Some("dummy-token"));
    assert_runtime_prompt_uses_configured_user_home(fixture.config, true).await;
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn reconfigurable_runtime_prompt_uses_configured_user_home() {
    let fixture = provider_test_config(Some("dummy-token"));
    assert_runtime_prompt_uses_configured_user_home(fixture.config, false).await;
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn config_reload_preserves_runtime_user_home() {
    let mut fixture = provider_test_config(Some("dummy-token"));
    let original_user_home = tempdir().unwrap();
    let replacement_user_home = tempdir().unwrap();
    fs::create_dir_all(original_user_home.path().join(".agents")).unwrap();
    fs::create_dir_all(replacement_user_home.path().join(".agents")).unwrap();
    let original_agents_md = original_user_home.path().join(".agents/AGENTS.md");
    fs::write(&original_agents_md, "original stable guidance").unwrap();
    fs::write(
        replacement_user_home.path().join(".agents/AGENTS.md"),
        "replacement guidance",
    )
    .unwrap();
    fixture.config.user_home_dir = Some(original_user_home.path().to_path_buf());
    let host = RuntimeHost::new(fixture.config.clone()).unwrap();
    let runtime = host.default_runtime().await.unwrap();

    let mut reloaded = fixture.config;
    reloaded.user_home_dir = Some(replacement_user_home.path().to_path_buf());
    runtime.reload_config(&reloaded).await.unwrap();

    let prompt = runtime
        .preview_prompt(
            "inspect stable reloaded user guidance".into(),
            AuthorityClass::OperatorInstruction,
        )
        .await
        .unwrap();
    assert_eq!(
        prompt
            .loaded_agents_md
            .user_global_source
            .as_ref()
            .map(|source| source.path.as_path()),
        Some(original_agents_md.as_path())
    );
    assert!(prompt
        .system_sections
        .iter()
        .any(|section| section.content.contains("original stable guidance")));
    assert!(!prompt
        .system_sections
        .iter()
        .any(|section| section.content.contains("replacement guidance")));
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn debug_prompt_preview_uses_model_apply_patch_surface_even_when_tools_are_lowered() {
    let home = tempdir().unwrap();
    fs::write(
        home.path().join("config.json"),
        r#"{"model":{"default":"openai-codex/gpt-5.3-codex-spark"}}"#,
    )
    .unwrap();
    let config = AppConfig::load_with_home(Some(home.path().to_path_buf())).unwrap();
    let host = RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("done"))).unwrap();
    host.ensure_default_agent_identity().unwrap();
    let agent_id = host.config().default_agent_id.clone();

    let prompt = host
        .preview_agent_prompt(
            &agent_id,
            "inspect prompt".into(),
            AuthorityClass::OperatorInstruction,
        )
        .await
        .unwrap();
    let rendered = prompt.render_dump();

    assert!(rendered.contains("Current ApplyPatch surface is Codex DSL freeform"));
    assert!(rendered.contains("send raw `*** Begin Patch` / `*** End Patch` text directly"));
    assert!(!rendered.contains("Current ApplyPatch surface is a JSON/function tool"));
}
