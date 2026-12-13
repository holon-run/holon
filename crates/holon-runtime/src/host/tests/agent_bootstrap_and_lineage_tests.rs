#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn spawn_public_named_records_lineage_without_supervision() {
    let (_home, host) = test_host();
    let parent = default_runtime_settled(&host).await;

    let created = host
        .spawn_public_named_agent(
            parent,
            "release-bot",
            Some("coordinate release work".into()),
            AuthorityClass::OperatorInstruction,
            None,
            inherited_model_resolution("anthropic", "claude-sonnet-4-6"),
        )
        .await
        .unwrap();
    assert_eq!(created.identity.agent_id, "release-bot");
    assert_eq!(created.receipt.agent_id, "release-bot");
    assert_eq!(created.receipt.stage, AgentCreateStage::Bootstrapped);
    assert!(created.receipt.created);

    let identity = host
        .agent_identity_record("release-bot")
        .unwrap()
        .expect("public named identity should exist");
    assert_eq!(identity.parent_agent_id, None);
    assert_eq!(identity.delegated_from_task_id, None);
    assert_eq!(
        identity.lineage_parent_agent_id.as_deref(),
        Some(host.config().default_agent_id.as_str())
    );

    let target = host.get_public_agent("release-bot").await.unwrap();
    let summary = agent_summary_settled(&target).await;
    assert_eq!(
        summary.identity.lineage_parent_agent_id.as_deref(),
        Some(host.config().default_agent_id.as_str())
    );
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn operator_agent_tree_nests_supervised_child_and_allows_detail_navigation() {
    let (_home, host) = test_host();
    let parent = host.default_runtime().await.unwrap();
    let parent_agent_id = host.config().default_agent_id.clone();

    let spawned = invoke_new_subagent(
        &parent,
        "tree navigation work".into(),
        AuthorityClass::OperatorInstruction,
        None,
        None,
    )
    .await
    .unwrap();
    let child_agent_id = spawned.agent_id.clone();
    assert!(!spawned.task_handle.task_id.is_empty());

    let tree = ready_observer(|| host.operator_agent_tree()).await;
    assert_eq!(
        tree.roots.len(),
        1,
        "only the default agent should root the operator tree"
    );
    let root = &tree.roots[0];
    assert_eq!(root.agent.identity.agent_id, parent_agent_id);
    assert_eq!(root.children.len(), 1);
    let child = &root.children[0];
    assert_eq!(child.agent.identity.agent_id, child_agent_id);
    assert_eq!(
        child
            .canonical_relations
            .lineage
            .as_ref()
            .expect("child lineage")
            .parent_agent_id,
        parent_agent_id
    );
    assert!(
        child.canonical_relations.supervision.is_some(),
        "private child keeps its supervision attachment in the tree"
    );
    assert!(child.children.is_empty());
    assert_eq!(
        tree.into_agent_entries()
            .iter()
            .filter(|entry| entry.identity.agent_id == child_agent_id)
            .count(),
        1,
        "each active child appears exactly once in the operator tree"
    );

    // The operator can open the private child directly even though peers cannot enumerate it.
    let child_detail = host.operator_agent_detail(&child_agent_id).unwrap();
    assert_eq!(
        child_detail
            .canonical_relations
            .lineage
            .as_ref()
            .unwrap()
            .parent_agent_id,
        parent_agent_id
    );
    let parent_detail = host.operator_agent_detail(&parent_agent_id).unwrap();
    assert!(parent_detail
        .lineage_children
        .iter()
        .any(|record| record.child_agent_id == child_agent_id));
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn operator_agent_tree_keeps_unsupervised_public_named_lineage() {
    let (_home, host) = test_host();
    let parent = host.default_runtime().await.unwrap();
    let parent_agent_id = host.config().default_agent_id.clone();

    host.spawn_public_named_agent(
        parent,
        "release-bot",
        Some("coordinate release work".into()),
        AuthorityClass::OperatorInstruction,
        None,
        inherited_model_resolution("anthropic", "claude-sonnet-4-6"),
    )
    .await
    .unwrap();

    let tree = ready_observer(|| host.operator_agent_tree()).await;
    assert_eq!(tree.roots.len(), 1);
    let root = &tree.roots[0];
    assert_eq!(root.agent.identity.agent_id, parent_agent_id);
    let child = root
        .children
        .iter()
        .find(|node| node.agent.identity.agent_id == "release-bot")
        .expect("detached public named agent should stay nested under its lineage parent");
    assert!(
        child.canonical_relations.supervision.is_none(),
        "public named agents keep lineage without a supervision attachment"
    );
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn operator_agent_tree_hides_deleted_agent_but_keeps_history() {
    let (_home, host) = test_host();
    let parent = host.default_runtime().await.unwrap();
    host.spawn_public_named_agent(
        parent,
        "gone-bot",
        Some("temporary work".into()),
        AuthorityClass::OperatorInstruction,
        None,
        inherited_model_resolution("anthropic", "claude-sonnet-4-6"),
    )
    .await
    .unwrap();

    let (_, job, _) = host
        .begin_public_agent_deletion("gone-bot", false, "operator")
        .await
        .unwrap();
    host.execute_deletion_job(job).await.unwrap();

    let tree = ready_observer(|| host.operator_agent_tree()).await;
    assert!(
        !tree
            .into_agent_entries()
            .iter()
            .any(|entry| entry.identity.agent_id == "gone-bot"),
        "deleted identities must be hidden from the operator tree"
    );
    assert!(
        host.runtime_db()
            .agent_canonical_relations()
            .latest("gone-bot")
            .unwrap()
            .is_some(),
        "canonical relation history must remain queryable after deletion"
    );
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn private_child_initial_message_sets_task_label_and_supervision_provenance() {
    let (_home, host) = test_host();
    let parent = host.default_runtime().await.unwrap();
    let parent_agent_id = parent.agent_state().await.unwrap().id;
    let initial_message = "  investigate   remote\nTUI  access ".to_string();

    let spawned = invoke_new_subagent(
        &parent,
        initial_message.clone(),
        AuthorityClass::ExternalEvidence,
        None,
        None,
    )
    .await
    .unwrap();
    let task_id = spawned.task_handle.task_id.clone();
    let task = parent
        .storage()
        .latest_task_record(&task_id)
        .unwrap()
        .expect("supervision task should be persisted");
    assert_eq!(
        task.summary.as_deref(),
        Some("investigate remote TUI access")
    );

    let child = host.get_or_create_agent(&spawned.agent_id).await.unwrap();
    let messages = child.storage().read_recent_messages(10).unwrap();
    let delegated = messages
        .iter()
        .find(|message| {
            message
                .metadata
                .as_ref()
                .and_then(|metadata| metadata.get("delegated_task_id"))
                .and_then(|value| value.as_str())
                == Some(task_id.as_str())
        })
        .expect("child should receive the initial delegation message");
    assert_eq!(
        delegated.origin,
        MessageOrigin::Task {
            task_id: task_id.clone()
        }
    );
    assert_eq!(delegated.authority_class, AuthorityClass::ExternalEvidence);
    assert_eq!(
        delegated.metadata.as_ref().unwrap()["parent_supervised"],
        true
    );
    assert_eq!(
        delegated.metadata.as_ref().unwrap()["supervision_task_id"],
        task_id
    );
    assert_eq!(
        delegated.body,
        MessageBody::Text {
            text: initial_message
        }
    );

    assert!(host
        .bridge()
        .deliver_child_followup(
            &parent_agent_id,
            &task_id,
            &spawned.agent_id,
            "additional untrusted evidence",
            AuthorityClass::ExternalEvidence,
        )
        .await
        .unwrap());
    let messages = child.storage().read_recent_messages(10).unwrap();
    let followup = messages
        .iter()
        .find(|message| {
            message
                .metadata
                .as_ref()
                .and_then(|metadata| metadata.get("followup_via"))
                .and_then(|value| value.as_str())
                == Some("task_input")
        })
        .expect("child should receive the task input follow-up");
    assert_eq!(followup.authority_class, AuthorityClass::ExternalEvidence);
    assert_eq!(
        followup.metadata.as_ref().unwrap()["delegated_authority_class"],
        serde_json::json!("external_evidence")
    );
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn private_child_spawn_accepts_user_global_catalog_id_with_install_suffix() {
    let (home, host) = test_host();
    let template_dir = home
        .path()
        .join(".agents/agent_templates/code-reviewer@official");
    fs::create_dir_all(&template_dir).unwrap();
    fs::write(
        template_dir.join("AGENTS.md"),
        "# Official reviewer\n\nSynced reviewer template\n",
    )
    .unwrap();
    let parent = host.default_runtime().await.unwrap();

    let spawned = invoke_new_subagent(
        &parent,
        "review the implementation".into(),
        AuthorityClass::OperatorInstruction,
        Some("user_global:code-reviewer@official".into()),
        None,
    )
    .await
    .unwrap();

    let child_home = host.agent_data_dir(&spawned.agent_id);
    assert!(fs::read_to_string(child_home.join("AGENTS.md"))
        .unwrap()
        .starts_with("# Official reviewer\n\nSynced reviewer template\n"));
    assert!(!spawned.task_handle.task_id.is_empty());
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn private_child_archive_failure_preserves_recovery_and_failed_task_artifact() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!(
            "http://archive-user:archive-password@{}/api/callbacks/wake/callback-secret?token=query-secret#fragment-secret",
            listener.local_addr().unwrap()
        );
    drop(listener);
    let connection_error = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(2))
        .build()
        .unwrap()
        .get(url)
        .send()
        .await
        .unwrap_err();
    assert!(connection_error.is_connect());

    for (source, retryable) in [
        (anyhow::Error::new(connection_error), true),
        (
            anyhow::Error::new(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "temporary archive file access denied",
            )),
            false,
        ),
        (anyhow::anyhow!("archive path validation failed"), false),
        (
            anyhow::anyhow!(
                "Authorization: Bearer do-not-publish\nAuthorization: Bearer private second line"
            ),
            false,
        ),
    ] {
        let (_home, host) = test_host();
        let parent = host.default_runtime().await.unwrap();
        let identities_before = host.agent_identity_records().unwrap().len();
        let failed = crate::skills::RemoteSkillArchiveFetchFailed::new("owner/repo@skill", &source);
        let cause = failed.cause.clone();
        let hint = failed.recovery_hint();
        *host.inner.spawn_child_error.lock().unwrap() = Some(
            source
                .context(failed)
                .context("template skill setup failed")
                .context("upstream context: Authorization: Bearer outer-secret"),
        );

        let error = invoke_new_subagent(
            &parent,
            "review the implementation".into(),
            AuthorityClass::OperatorInstruction,
            None,
            None,
        )
        .await
        .expect_err("archive admission failure must not return a successful TaskHandle");
        let tool_error = crate::tool::tool_error_from_anyhow(&error);
        assert_eq!(tool_error.kind, "agent_invocation_failed");
        assert_eq!(
            tool_error.domain,
            Some(crate::runtime_error::RuntimeErrorDomain::Task)
        );
        assert_eq!(tool_error.retryable, retryable);
        assert_eq!(tool_error.recovery_hint.as_deref(), Some(hint));
        assert!(tool_error.message.contains("owner/repo@skill"));
        assert!(tool_error.message.contains(&cause));
        assert!(error
            .downcast_ref::<crate::skills::RemoteSkillArchiveFetchFailed>()
            .is_some());
        let rendered = tool_error.render_for_model(Some("InvokeAgent"));
        assert!(rendered.contains("owner/repo@skill"));
        assert!(rendered.contains(&cause));
        assert!(!rendered.contains("do-not-publish"));
        assert!(!rendered.contains("private second line"));
        assert!(!rendered.contains("before process exit"));

        let task_id = tool_error
            .details
            .as_ref()
            .and_then(|details| details.get("task_id"))
            .and_then(Value::as_str)
            .expect("failed admission must identify its persisted task");
        let task = parent
            .storage()
            .latest_task_record(task_id)
            .unwrap()
            .unwrap();
        assert_eq!(task.status, TaskStatus::Failed);
        let detail = task.detail.as_ref().unwrap();
        let persisted_cause = detail["error"].as_str().unwrap();
        assert!(persisted_cause.contains("owner/repo@skill"));
        assert!(persisted_cause.contains(&cause));
        assert!(!persisted_cause.contains("do-not-publish"));
        assert!(detail
            .get("child_agent_id")
            .and_then(Value::as_str)
            .is_none());
        let output = parent.task_output(task_id, false, 0).await.unwrap();
        let failure = output
            .task
            .failure_artifact
            .expect("failed admission must expose a failure artifact");
        assert_eq!(failure.task_id.as_deref(), Some(task_id));
        assert!(failure
            .source_chain
            .iter()
            .any(|entry| entry.contains("owner/repo@skill") && entry.contains(&cause)));
        assert!(!serde_json::to_string(&failure)
            .unwrap()
            .contains("do-not-publish"));
        for serialized in [
            rendered,
            serde_json::to_string(&tool_error).unwrap(),
            serde_json::to_string(&task).unwrap(),
            serde_json::to_string(&failure).unwrap(),
            serde_json::to_string(&crate::runtime_error::describe_runtime_error(&error)).unwrap(),
        ] {
            for secret in [
                "archive-user",
                "archive-password",
                "callback-secret",
                "query-secret",
                "fragment-secret",
                "do-not-publish",
                "private second line",
                "outer-secret",
            ] {
                assert!(!serialized.contains(secret), "{secret}: {serialized}");
            }
        }
        assert_eq!(
            host.agent_identity_records().unwrap().len(),
            identities_before
        );
    }
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn private_child_spawn_failure_preserves_safe_cause_in_tool_and_task_diagnostics() {
    let (_home, host) = test_host();
    let parent = host.default_runtime().await.unwrap();

    let error = invoke_new_subagent(
        &parent,
        "review the implementation".into(),
        AuthorityClass::OperatorInstruction,
        Some("user_global:reviewer%official".into()),
        None,
    )
    .await
    .expect_err("invalid template selector should fail after task creation");
    let tool_error = crate::tool::tool_error_from_anyhow(&error);

    assert_eq!(tool_error.kind, "agent_invocation_failed");
    assert_eq!(
        tool_error.domain,
        Some(crate::runtime_error::RuntimeErrorDomain::Task)
    );
    assert!(tool_error
        .message
        .contains("template install_id contains unsupported characters"));
    assert!(tool_error
        .source_chain
        .iter()
        .any(|cause| cause.contains("template install_id contains unsupported characters")));
    let task_id = tool_error
        .details
        .as_ref()
        .and_then(|details| details.get("task_id"))
        .and_then(Value::as_str)
        .expect("tool error should identify the failed supervision task");
    let rendered = tool_error.render_for_model(Some("InvokeAgent"));
    assert!(rendered.contains("template install_id contains unsupported characters"));

    let task = parent
        .storage()
        .latest_task_record(task_id)
        .unwrap()
        .expect("failed supervision task should remain persisted");
    assert_eq!(task.status, TaskStatus::Failed);
    assert_eq!(
        task.detail.as_ref().unwrap()["error"],
        "template install_id contains unsupported characters"
    );

    let output = parent.task_output(task_id, false, 0).await.unwrap();
    let failure = output
        .task
        .failure_artifact
        .expect("failed supervision task should expose a failure artifact");
    assert!(failure
        .source_chain
        .iter()
        .any(|cause| cause.contains("template install_id contains unsupported characters")));
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn legacy_child_spawn_failure_after_identity_creation_requests_deletion() {
    let home = tempdir().unwrap();
    write_test_model_config(home.path());
    let mut config = AppConfig::load_with_home(Some(home.path().to_path_buf())).unwrap();
    config.user_home_dir = Some(home.path().to_path_buf());
    config.workspace_dir = home.path().join("non-git-workspace");
    fs::create_dir_all(&config.workspace_dir).unwrap();
    let host = RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("done"))).unwrap();
    let parent = host.default_runtime().await.unwrap();
    let workspace = host
        .ensure_workspace_entry(host.config().workspace_dir.clone())
        .unwrap();
    parent.attach_workspace(&workspace).await.unwrap();
    parent
        .enter_workspace(
            &workspace,
            WorkspaceProjectionKind::CanonicalRoot,
            WorkspaceAccessMode::SharedRead,
            Some(host.config().workspace_dir.clone()),
            None,
        )
        .await
        .unwrap();

    let task = parent
        .schedule_child_agent_task(
            "fail after child creation".into(),
            "this prompt should never be delivered".into(),
            AuthorityClass::OperatorInstruction,
            ChildAgentWorkspaceMode::Worktree,
        )
        .await
        .unwrap();
    let terminal = wait_for_terminal_task(&parent, &task.id).await;
    assert_eq!(terminal.status, TaskStatus::Failed);
    let output = parent.task_output(&task.id, false, 0).await.unwrap();
    let child_agent_id = terminal
        .detail
        .as_ref()
        .and_then(|detail| detail.get("child_agent_id"))
        .and_then(Value::as_str)
        .unwrap_or_else(|| {
            panic!(
                "failed spawn should persist the created child identity: detail={:?}, output={}",
                terminal.detail, output.task.output_preview
            )
        });

    let deletion_job = host
        .runtime_db()
        .agent_deletions()
        .latest_for_agent(child_agent_id)
        .unwrap()
        .expect("failed spawn should create a canonical deletion job");
    assert_eq!(deletion_job.mode, AgentDeletionMode::Delete);
    assert_eq!(deletion_job.requested_by, "parent_task_spawn_failed");
    assert!(matches!(
        host.agent_identity_record(child_agent_id)
            .unwrap()
            .expect("child identity should remain represented")
            .status,
        AgentRegistryStatus::Deleting | AgentRegistryStatus::Deleted
    ));
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn private_child_spawn_accepts_explicit_model_selection() {
    let fixture = provider_test_config(Some("dummy-token"));
    let host = RuntimeHost::new(fixture.config).unwrap();
    let parent = host.default_runtime().await.unwrap();

    let spawned = invoke_new_subagent(
        &parent,
        "compare implementation".into(),
        AuthorityClass::OperatorInstruction,
        None,
        Some(crate::types::AgentModelRequest {
            provider: "anthropic".into(),
            model: "claude-haiku-4-5".into(),
            reasoning_effort: Some("high".into()),
            temperature: None,
            max_output_tokens: None,
            allow_fallback: Some(false),
        }),
    )
    .await
    .unwrap();

    let child = host.get_or_create_agent(&spawned.agent_id).await.unwrap();
    let child_summary = child.agent_summary().await.unwrap();
    assert_eq!(
        child_summary
            .model
            .override_model
            .as_ref()
            .unwrap()
            .as_string(),
        "anthropic@default/claude-haiku-4-5"
    );
    assert_eq!(
        child_summary.model.override_reasoning_effort.as_deref(),
        Some("high")
    );
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn private_child_spawn_rejects_unavailable_explicit_model_without_fallback() {
    let fixture = provider_test_config(Some("dummy-token"));
    let host = RuntimeHost::new(fixture.config).unwrap();
    let parent = host.default_runtime().await.unwrap();

    let error = invoke_new_subagent(
        &parent,
        "compare implementation".into(),
        AuthorityClass::OperatorInstruction,
        None,
        Some(crate::types::AgentModelRequest {
            provider: "openai".into(),
            model: "gpt-5.4".into(),
            reasoning_effort: None,
            temperature: None,
            max_output_tokens: None,
            allow_fallback: Some(false),
        }),
    )
    .await
    .expect_err("unavailable explicit model should be rejected before child creation");

    assert!(error.to_string().contains("requested model"));
    assert!(error.to_string().contains("unavailable"));
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn private_child_runtime_spawn_rejects_blank_initial_message() {
    let (_home, host) = test_host();
    let parent = host.default_runtime().await.unwrap();

    let error = invoke_new_subagent(
        &parent,
        "   \n\t  ".into(),
        AuthorityClass::OperatorInstruction,
        None,
        None,
    )
    .await
    .expect_err("blank private child initial_message should be rejected");

    assert!(error
        .to_string()
        .contains("agent invocation requires a non-empty message"));
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn independent_agent_initial_message_is_optional_and_inherits_only_attached_workspaces() {
    let (_home, host) = test_host();
    let parent = host.default_runtime().await.unwrap();
    let named_agent_id = "independent-no-bootstrap".to_string();
    let bootstrap_agent_id = "independent-bootstrap".to_string();
    let bootstrap_message_id = format!("agent_bootstrap_message:{bootstrap_agent_id}:1");
    let workspace_home = tempdir().unwrap();
    let workspace_path = workspace_home.path().to_path_buf();
    let workspace = host.ensure_workspace_entry(workspace_path.clone()).unwrap();
    parent.attach_workspace(&workspace).await.unwrap();
    parent
        .enter_workspace(
            &workspace,
            WorkspaceProjectionKind::CanonicalRoot,
            WorkspaceAccessMode::SharedRead,
            Some(workspace_path.clone()),
            None,
        )
        .await
        .unwrap();
    // The worktree projection only carries a durable cleanup
    // registration when the path is a real Git worktree (#4770 rule 4).
    let worktree_home = tempdir().unwrap();
    let worktree_path = worktree_home.path().join("checkout");
    let repo_path = worktree_home.path().join("repo");
    let run_git = |cwd: &std::path::Path, args: &[&str]| {
        let output = std::process::Command::new("git")
            .args(args)
            .current_dir(cwd)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    run_git(worktree_home.path(), &["init", "--quiet", "repo"]);
    run_git(
        &repo_path,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "--allow-empty",
            "--quiet",
            "-m",
            "fixture",
        ],
    );
    run_git(
        &repo_path,
        &[
            "worktree",
            "add",
            "--quiet",
            "-b",
            "feature/bootstrap",
            worktree_path.to_str().unwrap(),
        ],
    );
    parent
        .enter_worktree(
            repo_path.clone(),
            "main".into(),
            worktree_path.clone(),
            "feature/bootstrap".into(),
        )
        .await
        .unwrap();
    let parent_state = parent.agent_state().await.unwrap();
    assert!(parent_state.active_workspace_entry.is_some());
    assert!(parent_state.worktree_session.is_some());
    let parent_home_id = crate::types::agent_home_workspace_id(&parent_state.id);
    assert!(
        parent_state.attached_workspaces.contains(&parent_home_id),
        "parent state should contain its own agent home"
    );

    host.spawn_public_named_agent(
        parent.clone(),
        &named_agent_id,
        None,
        AuthorityClass::OperatorInstruction,
        None,
        inherited_model_resolution("anthropic", "claude-sonnet-4-6"),
    )
    .await
    .unwrap();

    let named = host.get_public_agent(&named_agent_id).await.unwrap();
    let named_state = named.agent_state().await.unwrap();
    let named_home_id = crate::types::agent_home_workspace_id(&named_agent_id);
    assert_eq!(
        named_state.attached_workspaces,
        vec![named_home_id, workspace.workspace_id.clone()]
    );
    assert!(
        !named_state.attached_workspaces.contains(&parent_home_id),
        "public named agent should not inherit the caller's agent home"
    );
    assert!(
        named_state.active_workspace_entry.is_none(),
        "public named creation should not inherit the caller's active workspace entry"
    );
    assert!(
        named_state.worktree_session.is_none(),
        "public named creation should not inherit the caller's worktree session"
    );
    assert!(
            named.storage().read_recent_messages(10).unwrap().is_empty(),
            "omitted initial_message must not enqueue a bootstrap message while no model provider is ready"
        );

    host.spawn_public_named_agent(
        parent,
        &bootstrap_agent_id,
        Some("bootstrap release lane".into()),
        AuthorityClass::OperatorInstruction,
        None,
        inherited_model_resolution("anthropic", "claude-sonnet-4-6"),
    )
    .await
    .unwrap();
    let bootstrap_named = host.get_public_agent(&bootstrap_agent_id).await.unwrap();
    let messages = bootstrap_named.storage().read_recent_messages(10).unwrap();
    let bootstrap = messages
        .iter()
        .find(|message| {
            message
                .metadata
                .as_ref()
                .and_then(|metadata| metadata.get("bootstrap"))
                .and_then(|value| value.as_bool())
                == Some(true)
        })
        .expect("public named initial_message should enqueue bootstrap input");
    assert_eq!(
        bootstrap.origin,
        MessageOrigin::System {
            subsystem: "spawn_agent".into()
        }
    );
    assert_eq!(
        bootstrap.metadata.as_ref().unwrap()["creator_agent_id"],
        host.config().default_agent_id
    );
    assert!(bootstrap
        .metadata
        .as_ref()
        .unwrap()
        .get("delegated_task_id")
        .is_none());
    assert_eq!(
        bootstrap.body,
        MessageBody::Text {
            text: "bootstrap release lane".into()
        }
    );

    let mut bootstrap_record = host
        .runtime_db()
        .agent_bootstraps()
        .latest(&bootstrap_agent_id)
        .unwrap()
        .unwrap();
    bootstrap_record.desired.initial_message = Some(AgentBootstrapInitialMessage {
        message_id: bootstrap_message_id.clone(),
        text: "bootstrap release lane".into(),
        authority_class: AuthorityClass::OperatorInstruction,
        creator_agent_id: host.config().default_agent_id.clone(),
    });
    bootstrap_record.initial_message.status = AgentBootstrapStepStatus::Failed;
    bootstrap_record.initial_message.last_error = Some("injected retry".into());
    bootstrap_record.revision = bootstrap_record.revision.saturating_add(1);
    bootstrap_record.updated_at = Utc::now();
    host.runtime_db()
        .agent_bootstraps()
        .upsert(&bootstrap_record)
        .unwrap();

    let (left, right) = tokio::join!(
        host.repair_public_agent(&bootstrap_agent_id),
        host.repair_public_agent(&bootstrap_agent_id)
    );
    assert_eq!(
        left.unwrap().bootstrap.unwrap().status,
        AgentBootstrapStatus::Ready
    );
    assert_eq!(
        right.unwrap().bootstrap.unwrap().status,
        AgentBootstrapStatus::Ready
    );
    let messages = bootstrap_named.storage().read_recent_messages(10).unwrap();
    assert_eq!(
        messages
            .iter()
            .filter(|message| message.id == bootstrap_message_id)
            .count(),
        1,
        "concurrent repair must not duplicate the bootstrap message"
    );
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn public_agent_creation_without_initial_message_enqueues_default_bootstrap() {
    let fixture = provider_test_config(Some("dummy-token"));
    let host = RuntimeHost::new(fixture.config).unwrap();
    let agent_id = "intro-agent".to_string();

    host.create_public_named_agent_with_name(
        &agent_id,
        None,
        None,
        None,
        Some("Intro Agent"),
        AgentBootstrapExecution::Inline,
        true,
    )
    .await
    .unwrap();

    let runtime = host.get_public_agent(&agent_id).await.unwrap();
    let messages = runtime.storage().read_recent_messages(10).unwrap();
    assert_eq!(
        messages.len(),
        1,
        "default bootstrap should enqueue exactly one initialization message"
    );
    let bootstrap = &messages[0];
    assert_eq!(
        bootstrap.id,
        format!("agent_bootstrap_message:{agent_id}:1"),
        "default bootstrap message must use the deterministic bootstrap id"
    );
    assert_eq!(bootstrap.kind, MessageKind::InternalFollowup);
    assert_eq!(
        bootstrap.origin,
        MessageOrigin::System {
            subsystem: "spawn_agent".into()
        }
    );
    assert_eq!(
        bootstrap.authority_class,
        AuthorityClass::RuntimeInstruction
    );
    assert_eq!(
        bootstrap.delivery_surface,
        Some(MessageDeliverySurface::RuntimeSystem)
    );
    assert_eq!(
        bootstrap.admission_context,
        Some(AdmissionContext::RuntimeOwned)
    );
    let metadata = bootstrap.metadata.as_ref().unwrap();
    assert_eq!(
        metadata.get("bootstrap").and_then(|value| value.as_bool()),
        Some(true)
    );
    assert_eq!(
        metadata
            .get("bootstrap_default")
            .and_then(|value| value.as_bool()),
        Some(true)
    );
    assert_eq!(
        bootstrap.body,
        MessageBody::Text {
            text: default_agent_bootstrap_initial_message_text(None)
        }
    );
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn default_bootstrap_message_follows_the_creation_time_language_hint() {
    let fixture = provider_test_config(Some("dummy-token"));
    let host = RuntimeHost::new(fixture.config).unwrap();
    let agent_id = "language-hint-agent".to_string();

    host.create_public_named_agent_for_user(
        &agent_id,
        None,
        Some("Language Hint Agent"),
        AgentBootstrapExecution::Inline,
        Some("zh-CN"),
        None,
        None,
    )
    .await
    .unwrap();

    let runtime = host.get_public_agent(&agent_id).await.unwrap();
    let messages = runtime.storage().read_recent_messages(10).unwrap();
    let bootstrap = messages
        .iter()
        .find(|message| message.id == format!("agent_bootstrap_message:{agent_id}:1"))
        .expect("default bootstrap should enqueue one initialization message");
    let MessageBody::Text { text } = &bootstrap.body else {
        panic!("bootstrap message must carry text");
    };
    assert!(
        text.contains("Respond in zh-CN for this first reply"),
        "bootstrap instruction should follow the creation-time language hint: {text}"
    );
    assert!(
        !text.contains("Choose the user's most likely language"),
        "the fallback language guidance must yield to the explicit hint: {text}"
    );
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn unmapped_creation_time_language_hint_keeps_the_default_guidance() {
    let fixture = provider_test_config(Some("dummy-token"));
    let host = RuntimeHost::new(fixture.config).unwrap();
    let agent_id = "language-hint-invalid".to_string();

    host.create_public_named_agent_for_user(
        &agent_id,
        None,
        Some("Language Hint Invalid"),
        AgentBootstrapExecution::Inline,
        Some("not a language tag"),
        None,
        None,
    )
    .await
    .unwrap();

    let runtime = host.get_public_agent(&agent_id).await.unwrap();
    let messages = runtime.storage().read_recent_messages(10).unwrap();
    let bootstrap = messages
        .iter()
        .find(|message| message.id == format!("agent_bootstrap_message:{agent_id}:1"))
        .expect("default bootstrap should enqueue one initialization message");
    assert_eq!(
        bootstrap.body,
        MessageBody::Text {
            text: default_agent_bootstrap_initial_message_text(None)
        }
    );
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn creation_time_language_hint_stays_bootstrap_local() {
    let fixture = provider_test_config(Some("dummy-token"));
    let host = RuntimeHost::new(fixture.config).unwrap();
    let agent_id = "language-hint-guard".to_string();

    host.create_public_named_agent_for_user(
        &agent_id,
        None,
        Some("Language Hint Guard"),
        AgentBootstrapExecution::Inline,
        Some("zh-CN"),
        None,
        None,
    )
    .await
    .unwrap();

    let detail = host.operator_agent_detail(&agent_id).unwrap();
    let identity = serde_json::to_string(&detail.identity).unwrap();
    assert!(
        !identity.contains("zh-CN"),
        "the response-language hint must not become an identity field: {identity}"
    );

    let runtime = host.get_public_agent(&agent_id).await.unwrap();
    let agent_home = runtime.agent_home();
    for relative in ["AGENTS.md", "memory/operator.md", "memory/self.md"] {
        let path = agent_home.join(relative);
        let Ok(content) = std::fs::read_to_string(&path) else {
            continue;
        };
        assert!(
            !content.contains("zh-CN"),
            "the response-language hint must not reach agent file {relative}: {content}"
        );
    }
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn response_language_hint_survives_bootstrap_repair() {
    let fixture = provider_test_config(Some("dummy-token"));
    let host = RuntimeHost::new(fixture.config).unwrap();
    let agent_id = "language-hint-repair".to_string();

    host.create_public_named_agent_for_user(
        &agent_id,
        None,
        Some("Language Hint Repair"),
        AgentBootstrapExecution::Inline,
        Some("zh-CN"),
        None,
        None,
    )
    .await
    .unwrap();

    let message_id = format!("agent_bootstrap_message:{agent_id}:1");
    let mut bootstrap_record = host
        .runtime_db()
        .agent_bootstraps()
        .latest(&agent_id)
        .unwrap()
        .unwrap();
    bootstrap_record.initial_message.status = AgentBootstrapStepStatus::Failed;
    bootstrap_record.initial_message.last_error = Some("injected retry".into());
    bootstrap_record.revision = bootstrap_record.revision.saturating_add(1);
    bootstrap_record.updated_at = Utc::now();
    host.runtime_db()
        .agent_bootstraps()
        .upsert(&bootstrap_record)
        .unwrap();

    host.repair_public_agent(&agent_id).await.unwrap();

    let runtime = host.get_public_agent(&agent_id).await.unwrap();
    let messages = runtime.storage().read_recent_messages(10).unwrap();
    let bootstrap = messages
        .iter()
        .find(|message| message.id == message_id)
        .expect("repair should re-enqueue the bootstrap message");
    let MessageBody::Text { text } = &bootstrap.body else {
        panic!("bootstrap message must carry text");
    };
    assert!(
        text.contains("Respond in zh-CN for this first reply"),
        "bootstrap retry must reuse the persisted one-time hint: {text}"
    );
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn explicit_initial_message_bootstrap_has_no_default_marker() {
    let fixture = provider_test_config(Some("dummy-token"));
    let host = RuntimeHost::new(fixture.config).unwrap();
    let parent = host.default_runtime().await.unwrap();
    let agent_id = "explicit-bootstrap".to_string();

    host.spawn_public_named_agent(
        parent,
        &agent_id,
        Some("bootstrap release lane".into()),
        AuthorityClass::OperatorInstruction,
        None,
        inherited_model_resolution("anthropic", "claude-sonnet-4-6"),
    )
    .await
    .unwrap();

    let runtime = host.get_public_agent(&agent_id).await.unwrap();
    let messages = runtime.storage().read_recent_messages(10).unwrap();
    let bootstrap = messages
        .iter()
        .find(|message| message.id == format!("agent_bootstrap_message:{agent_id}:1"))
        .expect("explicit initial_message should still enqueue its bootstrap input");
    let metadata = bootstrap.metadata.as_ref().unwrap();
    assert!(
        metadata.get("bootstrap_default").is_none(),
        "explicit initial_message must not be marked as the default bootstrap"
    );
    assert_eq!(
        messages
            .iter()
            .filter(|message| message
                .metadata
                .as_ref()
                .and_then(|metadata| metadata.get("bootstrap"))
                .and_then(|value| value.as_bool())
                == Some(true))
            .count(),
        1,
        "explicit initial_message must not also trigger the default bootstrap"
    );
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn legacy_creation_without_default_intent_stays_silent() {
    let fixture = provider_test_config(Some("dummy-token"));
    let host = RuntimeHost::new(fixture.config).unwrap();

    host.create_public_named_agent("legacy-silent", None, None, None)
        .await
        .unwrap();

    let runtime = host.get_public_agent("legacy-silent").await.unwrap();
    assert!(
        runtime
            .storage()
            .read_recent_messages(10)
            .unwrap()
            .is_empty(),
        "legacy creation without the default intent must stay silent even with a ready provider"
    );
}

include!("../../host_deletion_tests.rs");
include!("../../host_deletion_reference_tests.rs");

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn default_bootstrap_intent_is_dropped_without_ready_provider() {
    let (_home, host) = test_host();

    host.create_public_named_agent_with_name(
        "no-provider-intro",
        None,
        None,
        None,
        Some("No Provider Intro"),
        AgentBootstrapExecution::Inline,
        true,
    )
    .await
    .unwrap();

    let runtime = host.get_public_agent("no-provider-intro").await.unwrap();
    assert!(
        runtime
            .storage()
            .read_recent_messages(10)
            .unwrap()
            .is_empty(),
        "default bootstrap intent must be dropped when no model provider is ready"
    );
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn spawn_public_named_resolves_parent_agent_template_catalog() {
    let (_home, host) = test_host();
    let parent = host.default_runtime().await.unwrap();
    let parent_state = parent.agent_state().await.unwrap();
    let parent_agent_home = host.agent_data_dir(&parent_state.id);
    let template_dir = parent_agent_home.join("agent_templates").join("worker");
    fs::create_dir_all(&template_dir).unwrap();
    fs::write(
        template_dir.join("AGENTS.md"),
        "# Parent worker\n\nParent catalog worker\n",
    )
    .unwrap();

    host.spawn_public_named_agent(
        parent,
        "worker-bot",
        None,
        AuthorityClass::OperatorInstruction,
        Some("worker".into()),
        inherited_model_resolution("anthropic", "claude-sonnet-4-6"),
    )
    .await
    .unwrap();

    let named_home = host.agent_data_dir("worker-bot");
    let agents_md = fs::read_to_string(named_home.join("AGENTS.md")).unwrap();
    assert!(agents_md.starts_with("# Parent worker\n\nParent catalog worker\n"));
    assert!(agents_md.contains("## Holon Agent Home"));
    assert!(agents_md.contains("`agent_home` is this agent's default workspace"));
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn agent_summary_reports_runtime_default_then_override_and_clear() {
    let mut fixture = provider_test_config(Some("dummy-token"));
    // Mirror a load-time materialized fallback list: unset fallbacks
    // default to auto, so production configs still keep an available
    // provider when the override route itself is unauthenticated.
    fixture.config.fallback_models =
        vec![ModelRouteRef::parse_compatible("anthropic/claude-sonnet-5").unwrap()];
    let host = RuntimeHost::new(fixture.config).unwrap();
    let runtime = host
        .default_runtime_bootstrapped_observed(None)
        .await
        .unwrap();
    // This test checks the model projection on committed state. Keep the
    // idle scheduler from opening a publication fence during the reads.
    let _run_loop = runtime.pause_run_loop_for_monitor_test().await;

    let inherited = runtime.agent_summary().await.unwrap();
    assert_eq!(
        inherited.model.source,
        crate::types::AgentModelSource::RuntimeDefault
    );
    assert_eq!(
        inherited.model.effective_model.as_string(),
        "anthropic@default/claude-sonnet-5"
    );
    assert!(inherited.model.override_model.is_none());
    assert_eq!(
        inherited
            .model
            .resolved_policy
            .prompt_budget_estimated_tokens,
        900_000
    );

    let updated = runtime
        .set_model_override(
            ModelRouteRef::parse_compatible("openai@default/gpt-5.4").unwrap(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        updated.source,
        crate::types::AgentModelSource::AgentOverride
    );
    assert_eq!(
        updated.effective_model.as_string(),
        "openai@default/gpt-5.4"
    );
    assert_eq!(
        updated.runtime_default_model.as_string(),
        "anthropic@default/claude-sonnet-5"
    );
    assert_eq!(
        updated
            .effective_fallback_models
            .iter()
            .map(|model| model.as_string())
            .collect::<Vec<_>>(),
        vec!["anthropic@default/claude-sonnet-5"]
    );
    assert_eq!(
        updated.resolved_policy.prompt_budget_estimated_tokens,
        258_400
    );
    assert_eq!(
        updated.resolved_policy.source,
        crate::model_catalog::ModelMetadataSource::ConservativeBuiltin
    );

    let summary = runtime.agent_summary().await.unwrap();
    assert_eq!(summary.agent.model_override, updated.override_model);
    assert_eq!(summary.model, updated);

    let cleared = runtime.clear_model_override().await.unwrap();
    assert_eq!(
        cleared.source,
        crate::types::AgentModelSource::RuntimeDefault
    );
    assert!(cleared.override_model.is_none());
    assert_eq!(
        cleared.effective_model.as_string(),
        "anthropic@default/claude-sonnet-5"
    );
    assert_eq!(
        cleared.resolved_policy.prompt_budget_estimated_tokens,
        900_000
    );
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn recovered_runtime_reapplies_persisted_model_override_to_provider_chain() {
    let fixture = provider_test_config(Some("dummy-token"));
    let host = RuntimeHost::new(fixture.config.clone()).unwrap();
    host.ensure_default_agent_identity().unwrap();
    let bridge = RuntimeHostBridge {
        inner: Arc::downgrade(&host.inner),
        owner_activation: None,
    };
    let storage = AppStorage::new_for_agent(
        fixture.config.data_dir.clone(),
        "default",
        host.runtime_db().clone(),
    )
    .unwrap();
    let mut state = AgentState::new("default");
    state.model_override =
        Some(ModelRouteRef::parse_compatible("anthropic/claude-haiku-4-5").unwrap());
    storage.write_agent_for_fixture(&state).unwrap();

    let runtime = RuntimeHandle::new_reconfigurable_with_host_bridge(
        "default",
        fixture.config.data_dir.clone(),
        fixture.config.workspace_dir.clone(),
        fixture.config.callback_base_url.clone(),
        fixture.config.clone(),
        fixture.config.default_agent_id.clone(),
        host.runtime_context_config(),
        host.runtime_db().clone(),
        bridge,
        host.inner.event_bus.clone(),
    )
    .unwrap();

    assert_eq!(
        runtime.current_provider().await.configured_model_refs(),
        vec!["anthropic@default/claude-haiku-4-5".to_string()]
    );
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn child_runtime_reconfigures_provider_when_inheriting_model_override() {
    let fixture = provider_test_config(Some("dummy-token"));
    let host = RuntimeHost::new(fixture.config).unwrap();
    let parent = host.default_runtime().await.unwrap();
    parent
        .set_model_override(
            ModelRouteRef::parse_compatible("anthropic@default/claude-haiku-4-5").unwrap(),
            None,
        )
        .await
        .unwrap();
    let parent_state = parent.agent_state().await.unwrap();
    let parent_agent_home = host.agent_data_dir(&parent_state.id);
    let task = test_child_supervision_task(&parent_state.id, "task-1");
    let child_identity = host
        .create_child_identity(&parent_state.id, &task, None, None, &parent_agent_home)
        .await
        .unwrap();
    let relations = host
        .runtime_db()
        .agent_canonical_relations()
        .latest(&child_identity.agent_id)
        .unwrap()
        .unwrap();
    assert_eq!(
        relations.sources.lineage,
        Some(crate::types::AgentCanonicalValueSource::Canonical)
    );
    assert_eq!(
        relations.sources.supervision,
        Some(crate::types::AgentCanonicalValueSource::Canonical)
    );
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
    let child_home = host.agent_data_dir(&child_identity.agent_id);
    assert!(child_home.join("AGENTS.md").is_file());
    assert!(std::fs::read_to_string(child_home.join("AGENTS.md"))
        .unwrap()
        .contains("## Holon Agent Home"));
    assert!(child_home.join("memory/self.md").is_file());
    assert!(child_home.join("memory/operator.md").is_file());
    assert!(child_home.join("notes").is_dir());
    assert!(child_home.join("work").is_dir());
    assert!(child_home.join("skills").is_dir());
    assert!(child_home.join(".holon/state").is_dir());
    assert!(child_home.join(".holon/ledger").is_dir());
    assert!(child_home.join(".holon/indexes").is_dir());
    assert!(child_home.join(".holon/cache").is_dir());
    let child = host
        .get_or_create_agent(&child_identity.agent_id)
        .await
        .unwrap();

    child
        .inherit_from_parent_state(&parent_state)
        .await
        .unwrap();

    assert_eq!(
        child.current_provider().await.configured_model_refs(),
        vec!["anthropic@default/claude-haiku-4-5".to_string()]
    );
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn child_identity_template_resolves_parent_agent_template_catalog() {
    let fixture = provider_test_config(Some("dummy-token"));
    let host = RuntimeHost::new(fixture.config).unwrap();
    let parent = host.default_runtime().await.unwrap();
    let parent_state = parent.agent_state().await.unwrap();
    let parent_agent_home = host.agent_data_dir(&parent_state.id);
    let template_dir = parent_agent_home.join("agent_templates").join("worker");
    fs::create_dir_all(&template_dir).unwrap();
    fs::write(template_dir.join("AGENTS.md"), "parent catalog worker").unwrap();

    let task = test_child_supervision_task(&parent_state.id, "task-1");
    let child_identity = host
        .create_child_identity(&parent_state.id, &task, Some("worker"), None, &parent_agent_home)
        .await
        .unwrap();
    let child_home = host.agent_data_dir(&child_identity.agent_id);
    let agents_md = fs::read_to_string(child_home.join("AGENTS.md")).unwrap();

    assert!(agents_md.contains("parent catalog worker"));
    assert!(child_home.join("memory/self.md").is_file());
    assert!(child_home.join("memory/operator.md").is_file());
    assert!(child_home.join(".holon/state").is_dir());
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn create_named_agent_rejects_conflicting_existing_identity() {
    let (_home, host) = test_host();
    let agent_id = "conflicting-release-bot";

    let child = AgentIdentityRecord::new(
        agent_id,
        AgentKind::Child,
        AgentVisibility::Private,
        AgentOwnership::ParentSupervised,
        AgentProfilePreset::PrivateChild,
        Some(host.config().default_agent_id.clone()),
        Some("task-1".into()),
    );
    host.append_agent_identity(&child).unwrap();
    host.runtime_db().agent_identities().upsert(&child).unwrap();

    let error = host
        .create_named_agent(agent_id, None)
        .await
        .err()
        .expect("conflicting identity should fail named-agent creation");
    assert!(error.to_string().contains("different identity type"));
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn create_named_agent_rejects_temporary_prefix() {
    let (_home, host) = test_host();

    let error = host
        .create_named_agent("tmp_release_bot", None)
        .await
        .err()
        .expect("temporary prefix should be reserved");
    assert!(error.to_string().contains("reserved temporary prefix"));
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn create_reincarnates_deleted_temporary_child_without_old_supervision() {
    let (_home, host) = test_host();
    let parent = host.default_runtime().await.unwrap();
    let child = retained_cleanup_fixture(&host, "tmp_child_reincarnation");
    let request = || CreateAgentRequest {
        execution_driver: None,
        acp_model: None,
        agent_id: child.agent_id.clone(),
        name: None,
        template: None,
        initial_message: None,
        authority_class: AuthorityClass::OperatorInstruction,
        model_resolution: None,
        lineage_parent_agent_id: None,
        inherit_parent_runtime: false,
    };
    let active_error = parent
        .agent_creation_service()
        .create(request())
        .await
        .unwrap_err();
    assert!(
        active_error
            .to_string()
            .contains("incompatible identity or lifecycle"),
        "unexpected error: {active_error:#}"
    );
    let job = host
        .begin_parent_agent_deletion(&parent, &child.agent_id, child.incarnation)
        .await
        .unwrap();
    let pending_error = parent
        .agent_creation_service()
        .create(request())
        .await
        .unwrap_err();
    assert!(
        pending_error.to_string().contains("deletion_incomplete"),
        "unexpected error: {pending_error:#}"
    );
    host.execute_deletion_job(job.clone()).await.unwrap();
    assert_eq!(
        host.runtime_db()
            .agent_deletions()
            .latest_for_agent(&child.agent_id)
            .unwrap()
            .unwrap()
            .status,
        AgentDeletionStatus::Completed
    );

    let recreated = parent
        .agent_creation_service()
        .create(request())
        .await
        .unwrap();
    let fresh = recreated.identity;
    assert!(recreated.receipt.created);
    assert_eq!(fresh.agent_id, child.agent_id);
    assert_eq!(fresh.incarnation, child.incarnation + 1);
    assert_eq!(fresh.status, AgentRegistryStatus::Active);
    assert_eq!(fresh.kind, AgentKind::Named);
    assert_eq!(fresh.visibility, AgentVisibility::Public);
    assert_eq!(fresh.ownership, AgentOwnership::SelfOwned);
    assert_eq!(fresh.parent_agent_id, None);
    let fresh_record = host
        .agent_identity_record(&child.agent_id)
        .unwrap()
        .unwrap();
    assert_eq!(fresh_record.delegated_from_task_id, None);

    let stale = host
        .begin_parent_agent_deletion(&parent, &child.agent_id, child.incarnation)
        .await
        .unwrap_err();
    assert!(stale.to_string().contains("stale_incarnation"));
    assert_eq!(
        host.agent_identity_record(&child.agent_id)
            .unwrap()
            .unwrap(),
        fresh_record
    );
    assert_eq!(
        host.runtime_db()
            .agent_deletions()
            .latest_for_agent(&child.agent_id)
            .unwrap()
            .unwrap()
            .deletion_id,
        job.deletion_id
    );
    host.shutdown().await.unwrap();
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn unknown_named_agents_are_not_auto_created() {
    let (_home, host) = test_host();

    let error = host
        .get_or_create_agent("release-bot")
        .await
        .err()
        .expect("unknown named agent should fail");
    assert!(error.to_string().contains("create it first"));
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn parent_summary_shows_private_children_but_public_listing_hides_them() {
    let (_home, host) = test_host();
    let default_runtime = default_runtime_settled(&host).await;

    let child = AgentIdentityRecord::new(
        "child_test",
        AgentKind::Child,
        AgentVisibility::Private,
        AgentOwnership::ParentSupervised,
        AgentProfilePreset::PrivateChild,
        Some(host.config().default_agent_id.clone()),
        Some("task-1".into()),
    );
    host.append_agent_identity(&child).unwrap();
    host.runtime_db().agent_identities().upsert(&child).unwrap();

    let child_storage = host.agent_storage("child_test").unwrap();
    let mut child_state = AgentState::new("child_test");
    child_state.status = AgentStatus::AwakeRunning;
    child_state.pending = 1;
    child_state.current_run_id = Some("run-1".into());
    child_storage.write_agent_for_fixture(&child_state).unwrap();
    child_storage
        .append_task(&TaskRecord {
            id: "task-1".into(),
            agent_id: "child_test".into(),
            kind: crate::types::TaskKind::CommandTask,
            status: TaskStatus::Running,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
            parent_message_id: None,
            work_item_id: None,
            summary: Some("child task".into()),
            detail: Some(serde_json::json!({ "wait_policy": "background" })),
            recovery: None,
        })
        .unwrap();

    let summary = agent_summary_settled(&default_runtime).await;
    assert_eq!(summary.identity.kind, AgentKind::Default);
    assert_eq!(summary.active_children.len(), 1);
    assert_eq!(summary.active_children[0].identity.agent_id, "child_test");
    assert_eq!(summary.active_children[0].identity.kind, AgentKind::Child);
    assert_eq!(
        summary.active_children[0].identity.visibility,
        AgentVisibility::Private
    );
    assert_eq!(
        summary.active_children[0].observability.phase,
        crate::types::ChildAgentPhase::Running
    );
    {
        let registry = host.inner.runtimes.read().await;
        assert!(
            !registry.agents.contains_key("child_test"),
            "child summary inspection should not start the child runtime"
        );
    }

    let listed = host
        .list_agents()
        .await
        .unwrap()
        .into_iter()
        .map(|summary| summary.identity.agent_id.clone())
        .collect::<Vec<_>>();
    assert!(listed.contains(&host.config().default_agent_id));
    assert!(!listed.contains(&"child_test".to_string()));
}
