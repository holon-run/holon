use super::*;
use crate::provider::{
    AgentProvider, ConversationMessage, ProviderTurnRequest, ProviderTurnResponse, StubProvider,
};
use crate::runtime::scheduler_executor::{RunLoopPoll, SchedulerDecisionExecutor};
use crate::runtime::LoopControlOptions;
use crate::tool::error::tool_error_from_anyhow;
use crate::types::{
    AuthorityClass, CommandTaskSpec, ExecCommandDuplicatePolicy, MessageBody, MessageEnvelope,
    MessageKind, MessageOrigin, Priority, TaskKind, TaskRecord, TaskStatus, WorktreeAvailability,
};
use serde_json::json;

#[derive(Default)]
struct CapturePromptProvider {
    prompts: tokio::sync::Mutex<Vec<String>>,
}

#[async_trait::async_trait]
impl AgentProvider for CapturePromptProvider {
    async fn complete_turn(&self, request: ProviderTurnRequest) -> Result<ProviderTurnResponse> {
        let mut parts: Vec<&str> = request
            .prompt_frame
            .context_blocks
            .iter()
            .map(|block| block.text.as_str())
            .collect();
        for message in &request.conversation {
            match message {
                ConversationMessage::UserText(text) => parts.push(text),
                ConversationMessage::UserBlocks(blocks) => {
                    parts.extend(blocks.iter().map(|block| block.text.as_str()));
                }
                _ => {}
            }
        }
        self.prompts.lock().await.push(parts.join("\n"));
        StubProvider::new("acknowledged")
            .complete_turn(request)
            .await
    }

    fn configured_model_refs(&self) -> Vec<String> {
        StubProvider::new("").configured_model_refs()
    }
}

fn operator_prompt(agent_id: &str, text: &str) -> MessageEnvelope {
    MessageEnvelope::new(
        agent_id,
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: Some("operator".into()),
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text { text: text.into() },
    )
}

fn command_spec(cmd: &str, workdir: Option<String>) -> CommandTaskSpec {
    CommandTaskSpec {
        cmd: cmd.into(),
        workdir,
        shell: None,
        login: false,
        tty: false,
        yield_time_ms: 5_000,
        max_output_tokens: None,
        accepts_input: false,
        terminal_reentry: false,
    }
}

async fn run_exec_command(
    runtime: &RuntimeHandle,
    cmd: &str,
    workdir: Option<String>,
) -> Result<crate::types::ExecCommandResult> {
    runtime
        .managed_tasks()
        .execute_exec_command_with_capture(
            command_spec(cmd, workdir),
            ExecCommandDuplicatePolicy::StartNew,
            &AuthorityClass::OperatorInstruction,
            None,
            None,
            None,
        )
        .await
        .map(|execution| execution.result)
}

async fn run_apply_patch(runtime: &RuntimeHandle) -> Result<crate::tool::ToolResult> {
    let agent_id = runtime.agent_id().await?;
    let patch = "*** Begin Patch\n*** Add File: probe_5184.txt\n+probe\n*** End Patch\n";
    crate::tool::tools::apply_patch_tool::execute(
        runtime,
        &agent_id,
        &AuthorityClass::OperatorInstruction,
        &json!({ "patch": patch }),
    )
    .await
}

fn assert_unavailable_error(
    error: &anyhow::Error,
    expected_status: &str,
    expected_reason: &str,
    repo: &Path,
    branch: &str,
    commit: &str,
) {
    let tool_error = tool_error_from_anyhow(error);
    assert_eq!(
        tool_error.kind, "execution_root_unavailable",
        "unexpected error: {tool_error:?}"
    );
    let details = tool_error
        .details
        .as_ref()
        .expect("execution_root_unavailable details");
    assert_eq!(details["status"], expected_status, "details: {details}");
    assert_eq!(details["reason"], expected_reason, "details: {details}");
    assert_eq!(
        details["last_known_repository"],
        repo.display().to_string(),
        "details: {details}"
    );
    assert_eq!(details["last_known_branch"], branch, "details: {details}");
    assert_eq!(
        details["last_known_head_commit"], commit,
        "details: {details}"
    );
    assert!(
        tool_error.message.contains(&repo.display().to_string())
            && tool_error.message.contains(branch)
            && tool_error.message.contains(commit),
        "message missing last-known metadata: {}",
        tool_error.message
    );
}

#[tokio::test]
async fn external_normal_removal_allows_wake_chat_status_refuses_stale_commands_and_continues(
) -> Result<()> {
    let home = tempdir()?;
    let repo = init_git_repo();
    let workspace = WorkspaceEntry::new("ws-5184", repo.path().to_path_buf(), Some("demo".into()));
    let provider = Arc::new(CapturePromptProvider::default());
    let runtime = RuntimeHandle::new(
        "dev-5184",
        home.path().join("agent"),
        workspace.clone(),
        String::new(),
        provider.clone(),
        "dev-5184".into(),
        context_config(),
    )?;

    let created = runtime
        .create_worktree_for_workspace(
            &workspace.workspace_id,
            "feat-5184",
            "main",
            None,
            true,
            ExistingWorktreePolicy::Error,
            None,
        )
        .await?;
    let wt_id = created.execution_root_id.unwrap();
    let wt_path = created.worktree_path.unwrap();
    std::fs::write(wt_path.join("work.txt"), "progress\n")?;
    git(&wt_path, &["add", "work.txt"]);
    git(&wt_path, &["commit", "-m", "work in progress"]);
    let head_commit = git(&wt_path, &["rev-parse", "HEAD"]);
    // Refresh registry head_commit via GetWorkspaceState while live.
    let live_state = runtime.workspace_state_result().await?;
    let live_root = live_state
        .execution_roots
        .iter()
        .find(|entry| entry.execution_root_id == wt_id)
        .unwrap();
    assert_eq!(
        live_root.worktree.as_ref().unwrap().availability,
        Some(WorktreeAvailability::Available)
    );
    let mut persisted = runtime
        .inner
        .runtime_db
        .execution_root_entries()
        .get(&wt_id)?
        .unwrap();
    persisted.worktree.as_mut().unwrap().head_commit = Some(head_commit.clone());
    runtime
        .inner
        .runtime_db
        .execution_root_entries()
        .upsert(&persisted)?;

    // External normal removal via git (branch ref preserved).
    git(
        repo.path(),
        &["worktree", "remove", wt_path.to_str().unwrap()],
    );

    // Pure status query does not mutate active projection or archive registration.
    let active_before = runtime.agent_state().await?.active_workspace_entry;
    let state_after_remove = runtime.workspace_state_result().await?;
    assert_eq!(
        runtime.agent_state().await?.active_workspace_entry,
        active_before
    );
    let inspected = state_after_remove
        .execution_roots
        .iter()
        .find(|entry| entry.execution_root_id == wt_id)
        .unwrap();
    assert!(inspected.removed_at.is_none());
    let inspected_wt = inspected.worktree.as_ref().unwrap();
    assert_eq!(
        inspected_wt.availability,
        Some(WorktreeAvailability::Unavailable)
    );
    assert_eq!(inspected_wt.branch.as_deref(), Some("feat-5184"));
    assert_eq!(
        inspected_wt.head_commit.as_deref(),
        Some(head_commit.as_str())
    );

    // Wake and chat after external removal.
    let msg = runtime
        .enqueue(operator_prompt(
            "dev-5184",
            "Status check after external worktree removal",
        ))
        .await?;
    let scheduler = SchedulerDecisionExecutor::new(&runtime);
    let RunLoopPoll::Message(scheduled) = scheduler.poll().await? else {
        anyhow::bail!("expected agent to wake after external worktree removal");
    };
    assert_eq!(scheduled.message.id, msg.id);
    runtime
        .process_scheduled_interactive_message_for_test(
            scheduled,
            LoopControlOptions {
                max_tool_rounds: None,
            },
        )
        .await?;
    let prompts = provider.prompts.lock().await;
    let prompt = prompts.first().expect("recorded turn prompt");
    assert!(prompt.contains("feat-5184"));
    assert!(prompt.contains(&head_commit));
    assert!(prompt.contains(&repo.path().display().to_string()));
    drop(prompts);

    // Project commands targeting default cwd or old root are refused without redirecting to AgentHome.
    let err_default = run_exec_command(&runtime, "pwd", None).await.unwrap_err();
    assert_unavailable_error(
        &err_default,
        "unavailable",
        "directory_missing",
        repo.path(),
        "feat-5184",
        &head_commit,
    );
    let err_old = run_exec_command(&runtime, "pwd", Some(wt_path.display().to_string()))
        .await
        .unwrap_err();
    assert_unavailable_error(
        &err_old,
        "unavailable",
        "directory_missing",
        repo.path(),
        "feat-5184",
        &head_commit,
    );
    let err_patch = run_apply_patch(&runtime).await.unwrap_err();
    assert_unavailable_error(
        &err_patch,
        "unavailable",
        "directory_missing",
        repo.path(),
        "feat-5184",
        &head_commit,
    );
    // Explicit AgentHome workdir is allowed (not targeting unavailable project root).
    let home_cmd = run_exec_command(
        &runtime,
        "pwd",
        Some(runtime.agent_home().display().to_string()),
    )
    .await?;
    assert!(matches!(
        home_cmd.outcome,
        crate::types::ExecCommandOutcome::Completed {
            exit_status: Some(0),
            ..
        }
    ));

    // Existing branch without live worktree reports conflict rather than guessing/resetting.
    let conflict = runtime
        .create_worktree_for_workspace(
            &workspace.workspace_id,
            "feat-5184",
            "main",
            None,
            true,
            ExistingWorktreePolicy::Reuse,
            None,
        )
        .await?;
    assert_eq!(conflict.disposition, "conflict");
    assert!(!conflict.activated);

    // Explicit continuation on a new verified worktree from the preserved branch succeeds.
    let resumed = runtime
        .create_worktree_for_workspace(
            &workspace.workspace_id,
            "feat-5184-resume",
            "feat-5184",
            None,
            true,
            ExistingWorktreePolicy::Error,
            None,
        )
        .await?;
    assert_eq!(resumed.disposition, "created");
    assert!(resumed.activated);
    assert_eq!(resumed.resolved_base_commit, head_commit);
    assert!(runtime
        .agent_state()
        .await?
        .projection_recovery_notice
        .is_none());

    // Project commands now execute cleanly in the new verified worktree.
    let ok_cmd = run_exec_command(&runtime, "cat work.txt", None).await?;
    match ok_cmd.outcome {
        crate::types::ExecCommandOutcome::Completed {
            exit_status: Some(0),
            stdout_preview,
            ..
        } => assert!(stdout_preview.as_deref().unwrap_or("").contains("progress")),
        other => panic!("expected completed command in resumed worktree, got {other:?}"),
    }
    Ok(())
}

#[tokio::test]
async fn lingering_git_record_and_replaced_directory_report_unavailable_allow_wake_and_reject_commands(
) -> Result<()> {
    for mode in [
        "lingering_git_record",
        "replaced_plain_dir",
        "replaced_worktree",
    ] {
        let home = tempdir()?;
        let repo = init_git_repo();
        let workspace = WorkspaceEntry::new("ws-mode", repo.path().to_path_buf(), None);
        let provider = Arc::new(CapturePromptProvider::default());
        let agent_id = format!("dev-{mode}");
        let runtime = RuntimeHandle::new(
            &agent_id,
            home.path().join("agent"),
            workspace.clone(),
            String::new(),
            provider.clone(),
            agent_id.clone(),
            context_config(),
        )?;
        let branch = format!("branch-{mode}");
        let created = runtime
            .create_worktree_for_workspace(
                &workspace.workspace_id,
                &branch,
                "main",
                None,
                true,
                ExistingWorktreePolicy::Error,
                None,
            )
            .await?;
        let wt_id = created.execution_root_id.unwrap();
        let wt_path = created.worktree_path.unwrap();
        let head_commit = created.branch_tip.unwrap();
        let active_before = runtime.agent_state().await?.active_workspace_entry.unwrap();

        match mode {
            "lingering_git_record" => {
                // Delete directory only, leaving Git worktree admin record intact.
                std::fs::remove_dir_all(&wt_path)?;
            }
            "replaced_plain_dir" => {
                std::fs::remove_dir_all(&wt_path)?;
                std::fs::create_dir_all(&wt_path)?;
                std::fs::write(wt_path.join("impostor.txt"), "do not touch\n")?;
            }
            "replaced_worktree" => {
                git(
                    repo.path(),
                    &["worktree", "remove", wt_path.to_str().unwrap()],
                );
                git(
                    repo.path(),
                    &[
                        "worktree",
                        "add",
                        "-b",
                        "hijacked-branch",
                        wt_path.to_str().unwrap(),
                        "main",
                    ],
                );
            }
            _ => unreachable!(),
        }

        // Pure status query marks root unavailable and preserves original branch & commit.
        let state = runtime.workspace_state_result().await?;
        assert_eq!(
            runtime.agent_state().await?.active_workspace_entry.as_ref(),
            Some(&active_before),
            "{mode}: pure status query must not mutate active projection"
        );
        let root = state
            .execution_roots
            .iter()
            .find(|entry| entry.execution_root_id == wt_id)
            .unwrap();
        assert!(root.removed_at.is_none(), "{mode}");
        let wt = root.worktree.as_ref().unwrap();
        assert_eq!(
            wt.availability,
            Some(WorktreeAvailability::Unavailable),
            "{mode}"
        );
        assert_eq!(
            wt.branch.as_deref(),
            Some(branch.as_str()),
            "{mode}: must not overwrite last-known branch"
        );
        assert_eq!(
            wt.head_commit.as_deref(),
            Some(head_commit.as_str()),
            "{mode}: must not overwrite last-known commit"
        );

        let expected_reason = if mode == "lingering_git_record" {
            "directory_missing_lingering_git_record"
        } else {
            "identity_mismatch"
        };

        // Wake and chat MUST succeed (not AuthorityBlocked).
        let msg = runtime
            .enqueue(operator_prompt(&agent_id, "Can you still talk?"))
            .await?;
        let scheduler = SchedulerDecisionExecutor::new(&runtime);
        let RunLoopPoll::Message(scheduled) = scheduler.poll().await? else {
            anyhow::bail!("{mode}: agent must wake and converse when worktree is unavailable");
        };
        assert_eq!(scheduled.message.id, msg.id);
        runtime
            .process_scheduled_interactive_message_for_test(
                scheduled,
                LoopControlOptions {
                    max_tool_rounds: None,
                },
            )
            .await?;
        if mode != "lingering_git_record" {
            // Replaced directory must not silently switch active projection to AgentHome.
            assert_eq!(
                runtime.agent_state().await?.active_workspace_entry.as_ref(),
                Some(&active_before),
                "{mode}: pure chat must not trigger recovery mutation"
            );
            // Switching to the replaced root ID must fail rather than return no_op.
            assert!(
                runtime
                    .switch_workspace_target(
                        WorkspaceSwitchTarget::ExecutionRootId(wt_id.clone()),
                        None
                    )
                    .await
                    .is_err(),
                "{mode}: switch to unavailable root must fail"
            );
        }

        // Commands and patches targeting the unavailable root must fail with last-known metadata.
        let err_default = run_exec_command(&runtime, "pwd", None).await.unwrap_err();
        assert_unavailable_error(
            &err_default,
            "unavailable",
            expected_reason,
            repo.path(),
            &branch,
            &head_commit,
        );
        let err_explicit = run_exec_command(&runtime, "pwd", Some(wt_path.display().to_string()))
            .await
            .unwrap_err();
        assert_unavailable_error(
            &err_explicit,
            "unavailable",
            expected_reason,
            repo.path(),
            &branch,
            &head_commit,
        );
        let err_patch = run_apply_patch(&runtime).await.unwrap_err();
        assert_unavailable_error(
            &err_patch,
            "unavailable",
            expected_reason,
            repo.path(),
            &branch,
            &head_commit,
        );
        if mode == "replaced_plain_dir" {
            assert!(!wt_path.join("probe_5184.txt").exists());
            assert_eq!(
                std::fs::read_to_string(wt_path.join("impostor.txt"))?,
                "do not touch\n"
            );
        }

        // Explicit recovery to a fresh verified worktree succeeds.
        let recovered = runtime
            .create_worktree_for_workspace(
                &workspace.workspace_id,
                &format!("resume-{mode}"),
                "main",
                None,
                true,
                ExistingWorktreePolicy::Error,
                None,
            )
            .await?;
        assert_eq!(recovered.disposition, "created");
        assert!(recovered.activated);
        let ok = run_exec_command(&runtime, "pwd", None).await?;
        assert!(matches!(
            ok.outcome,
            crate::types::ExecCommandOutcome::Completed {
                exit_status: Some(0),
                ..
            }
        ));
    }
    Ok(())
}

#[tokio::test]
async fn restart_preserves_conversation_and_explicit_recovery_after_loss_or_replacement(
) -> Result<()> {
    for replaced in [false, true] {
        let home = tempdir()?;
        let repo = init_git_repo();
        let workspace = WorkspaceEntry::new("ws-restart", repo.path().to_path_buf(), None);
        let branch = if replaced {
            "restart-replaced"
        } else {
            "restart-removed"
        };
        let (wt_id, wt_path, head_commit) = {
            let runtime = RuntimeHandle::new(
                "dev-restart",
                home.path().join("agent"),
                workspace.clone(),
                String::new(),
                Arc::new(StubProvider::new("ok")),
                "dev-restart".into(),
                context_config(),
            )?;
            let created = runtime
                .create_worktree_for_workspace(
                    &workspace.workspace_id,
                    branch,
                    "main",
                    None,
                    true,
                    ExistingWorktreePolicy::Error,
                    None,
                )
                .await?;
            let id = created.execution_root_id.unwrap();
            let path = created.worktree_path.unwrap();
            let head = created.branch_tip.unwrap();
            if replaced {
                std::fs::remove_dir_all(&path)?;
                std::fs::create_dir_all(&path)?;
            } else {
                git(repo.path(), &["worktree", "remove", path.to_str().unwrap()]);
            }
            (id, path, head)
        };

        // Reopen runtime after simulated daemon restart.
        let runtime = RuntimeHandle::new(
            "dev-restart",
            home.path().join("agent"),
            workspace.clone(),
            String::new(),
            Arc::new(CapturePromptProvider::default()),
            "dev-restart".into(),
            context_config(),
        )?;
        runtime.bootstrap_with_startup_observation(None).await?;

        let state = runtime.workspace_state_result().await?;
        let root = state
            .execution_roots
            .iter()
            .find(|entry| entry.execution_root_id == wt_id)
            .unwrap();
        assert_eq!(
            root.worktree.as_ref().unwrap().availability,
            Some(WorktreeAvailability::Unavailable)
        );
        assert_eq!(
            root.worktree.as_ref().unwrap().branch.as_deref(),
            Some(branch)
        );

        let msg = runtime
            .enqueue(operator_prompt("dev-restart", "Continue after restart"))
            .await?;
        let scheduler = SchedulerDecisionExecutor::new(&runtime);
        let RunLoopPoll::Message(scheduled) = scheduler.poll().await? else {
            anyhow::bail!("agent must wake after restart (replaced={replaced})");
        };
        assert_eq!(scheduled.message.id, msg.id);
        runtime
            .process_scheduled_interactive_message_for_test(
                scheduled,
                LoopControlOptions {
                    max_tool_rounds: None,
                },
            )
            .await?;

        // Stale-root command still refused with last-known metadata after restart.
        let err = run_exec_command(&runtime, "pwd", Some(wt_path.display().to_string()))
            .await
            .unwrap_err();
        assert_unavailable_error(
            &err,
            "unavailable",
            if replaced {
                "identity_mismatch"
            } else {
                "directory_missing"
            },
            repo.path(),
            branch,
            &head_commit,
        );

        // Explicit recovery after restart succeeds.
        let resumed = runtime
            .create_worktree_for_workspace(
                &workspace.workspace_id,
                &format!("{branch}-recovered"),
                branch,
                None,
                true,
                ExistingWorktreePolicy::Error,
                None,
            )
            .await?;
        assert_eq!(resumed.disposition, "created");
        assert!(resumed.activated);
        let ok = run_exec_command(&runtime, "pwd", None).await?;
        assert!(matches!(
            ok.outcome,
            crate::types::ExecCommandOutcome::Completed {
                exit_status: Some(0),
                ..
            }
        ));
    }
    Ok(())
}

#[tokio::test]
async fn active_remove_rejects_all_unsafe_preconditions_preserving_dir_and_ref_then_marks_removed(
) -> Result<()> {
    let (_home, host, runtime) = host_backed_test_runtime().await;
    let repo = init_git_repo();
    std::fs::write(repo.path().join(".gitignore"), "ignored.local\nbuild/\n")?;
    git(repo.path(), &["add", ".gitignore"]);
    git(repo.path(), &["commit", "-m", "add gitignore"]);

    // Repository-wide stashes predate the checkout and must survive its removal.
    for name in ["first", "second"] {
        std::fs::write(
            repo.path().join("src/lib.rs"),
            format!("pub fn {name}() {{}}\n"),
        )?;
        git(repo.path(), &["stash", "push", "-m", name]);
    }
    let stash_ids = git(repo.path(), &["stash", "list", "--format=%H"]);
    assert_eq!(stash_ids.lines().count(), 2);

    let workspace = runtime
        .attach_workspace_path(repo.path().to_path_buf())
        .await?
        .workspace;
    let created = runtime
        .create_worktree_for_workspace(
            &workspace.workspace_id,
            "feat-unmerged",
            "main",
            None,
            true,
            ExistingWorktreePolicy::Error,
            None,
        )
        .await?;
    let wt_id = created.execution_root_id.unwrap();
    let wt_path = created.worktree_path.unwrap();
    // Add an unmerged local commit to prove removal keeps local branch ref without requiring merge/push.
    std::fs::write(wt_path.join("unmerged.txt"), "keep-ref\n")?;
    git(&wt_path, &["add", "unmerged.txt"]);
    git(&wt_path, &["commit", "-m", "unmerged local commit"]);
    let expected_ref_oid = git(repo.path(), &["rev-parse", "refs/heads/feat-unmerged"]);
    let active_before = runtime.agent_state().await?.active_workspace_entry.unwrap();
    let rows = runtime.inner.runtime_db.execution_root_entries();

    let assert_untouched = |label: &str, active_now: Option<ActiveWorkspaceEntry>| {
        assert!(wt_path.is_dir(), "{label}: worktree directory must remain");
        assert_eq!(
            git(repo.path(), &["rev-parse", "refs/heads/feat-unmerged"]),
            expected_ref_oid,
            "{label}: branch ref must be unchanged"
        );
        assert!(
            rows.get(&wt_id).unwrap().unwrap().removed_at.is_none(),
            "{label}: registration must not be tombstoned"
        );
        assert_eq!(
            active_now.as_ref().map(|entry| &entry.execution_root_id),
            Some(&active_before.execution_root_id),
            "{label}: active projection must not switch on rejection"
        );
    };

    // 1. Dirty tracked file
    std::fs::write(wt_path.join("src/lib.rs"), "pub fn dirty() {}\n")?;
    let dirty = runtime
        .remove_registered_worktree(&wt_id, Some("canonical"), WorktreeBranchPolicy::Keep, None)
        .await?;
    assert_eq!(dirty.disposition, "retained_dirty");
    assert!(!dirty.removed && !dirty.switched);
    assert_untouched("dirty", runtime.agent_state().await?.active_workspace_entry);
    git(&wt_path, &["checkout", "--", "src/lib.rs"]);

    // 2. Untracked file
    std::fs::write(wt_path.join("untracked.tmp"), "temp\n")?;
    let untracked = runtime
        .remove_registered_worktree(&wt_id, Some("canonical"), WorktreeBranchPolicy::Keep, None)
        .await?;
    assert_eq!(untracked.disposition, "retained_dirty");
    assert!(!untracked.removed && !untracked.switched);
    assert!(untracked.changed_files.iter().any(|p| p == "untracked.tmp"));
    assert_untouched(
        "untracked",
        runtime.agent_state().await?.active_workspace_entry,
    );
    std::fs::remove_file(wt_path.join("untracked.tmp"))?;

    // 3. Ignored file
    std::fs::write(wt_path.join("ignored.local"), "secret-build-artifact\n")?;
    let ignored = runtime
        .remove_registered_worktree(&wt_id, Some("canonical"), WorktreeBranchPolicy::Keep, None)
        .await?;
    assert_eq!(ignored.disposition, "retained_dirty");
    assert!(!ignored.removed && !ignored.switched);
    assert!(ignored.changed_files.iter().any(|p| p == "ignored.local"));
    assert_untouched(
        "ignored",
        runtime.agent_state().await?.active_workspace_entry,
    );
    std::fs::remove_file(wt_path.join("ignored.local"))?;

    // 4. Locked worktree
    git(
        repo.path(),
        &[
            "worktree",
            "lock",
            "--reason",
            "active-edit",
            wt_path.to_str().unwrap(),
        ],
    );
    let lock_err = runtime
        .remove_registered_worktree(&wt_id, Some("canonical"), WorktreeBranchPolicy::Keep, None)
        .await
        .unwrap_err();
    assert_eq!(
        tool_error_from_anyhow(&lock_err).details.as_ref().unwrap()["reason"],
        "worktree_locked"
    );
    assert_untouched(
        "locked",
        runtime.agent_state().await?.active_workspace_entry,
    );
    git(
        repo.path(),
        &["worktree", "unlock", wt_path.to_str().unwrap()],
    );

    // 5a. Active nonterminal task referencing worktree
    let mut running_task = TaskRecord {
        id: crate::ids::task_id(),
        agent_id: runtime.agent_id().await?,
        kind: TaskKind::CommandTask,
        status: TaskStatus::Running,
        created_at: runtime.now(),
        updated_at: runtime.now(),
        parent_message_id: None,
        work_item_id: None,
        summary: Some("running command".into()),
        detail: Some(json!({
            "execution_root_id": wt_id,
            "workdir": wt_path.display().to_string(),
        })),
        recovery: None,
    };
    crate::runtime_db::repositories::upsert_task_for_fixture(
        &runtime.inner.runtime_db,
        &running_task,
    )?;
    let task_err = runtime
        .remove_registered_worktree(&wt_id, Some("canonical"), WorktreeBranchPolicy::Keep, None)
        .await
        .unwrap_err();
    assert_eq!(
        tool_error_from_anyhow(&task_err).details.as_ref().unwrap()["reason"],
        "worktree_occupied"
    );
    assert_untouched(
        "active-task",
        runtime.agent_state().await?.active_workspace_entry,
    );
    running_task.status = TaskStatus::Completed;
    crate::runtime_db::repositories::upsert_task_for_fixture(
        &runtime.inner.runtime_db,
        &running_task,
    )?;

    // 5b. Third-party active selection (without relying on legacy occupancy rows)
    host.create_named_agent("peer-agent", None).await?;
    let peer = host.get_public_agent("peer-agent").await?;
    peer.attach_workspace_path(repo.path().to_path_buf())
        .await?;
    let mut peer_state = peer.agent_state().await?;
    peer_state.active_workspace_entry = Some(ActiveWorkspaceEntry {
        workspace_id: workspace.workspace_id.clone(),
        workspace_anchor: workspace.workspace_anchor.clone(),
        execution_root_id: wt_id.clone(),
        execution_root: wt_path.clone(),
        projection_kind: WorkspaceProjectionKind::GitWorktreeRoot,
        access_mode: WorkspaceAccessMode::SharedRead,
        cwd: wt_path.clone(),
        occupancy_id: None,
        projection_metadata: None,
    });
    runtime
        .inner
        .runtime_db
        .agent_states()
        .upsert_for_fixture(&peer_state)?;
    let occ_err = runtime
        .remove_registered_worktree(&wt_id, Some("canonical"), WorktreeBranchPolicy::Keep, None)
        .await
        .unwrap_err();
    assert_eq!(
        tool_error_from_anyhow(&occ_err).details.as_ref().unwrap()["reason"],
        "worktree_occupied"
    );
    assert_untouched(
        "third-party-selection",
        runtime.agent_state().await?.active_workspace_entry,
    );
    peer_state.active_workspace_entry = None;
    runtime
        .inner
        .runtime_db
        .agent_states()
        .upsert_for_fixture(&peer_state)?;

    // 6. Identity mismatch (branch switched away from registered branch)
    git(&wt_path, &["checkout", "-b", "unexpected-branch"]);
    let mismatch_err = runtime
        .remove_registered_worktree(&wt_id, Some("canonical"), WorktreeBranchPolicy::Keep, None)
        .await
        .unwrap_err();
    assert_eq!(
        tool_error_from_anyhow(&mismatch_err)
            .details
            .as_ref()
            .unwrap()["reason"],
        "checkout_identity_mismatch"
    );
    assert_untouched(
        "identity-mismatch",
        runtime.agent_state().await?.active_workspace_entry,
    );
    git(&wt_path, &["checkout", "feat-unmerged"]);
    git(repo.path(), &["branch", "-D", "unexpected-branch"]);

    // Once clean, unlocked, unoccupied, and matching identity: active removal removes checkout
    // while preserving the unmerged local branch ref and marking availability as `removed`.
    assert!(git(&wt_path, &["status", "--porcelain"]).is_empty());
    assert_eq!(git(&wt_path, &["stash", "list", "--format=%H"]), stash_ids);
    let removed = runtime
        .remove_registered_worktree(&wt_id, Some("canonical"), WorktreeBranchPolicy::Keep, None)
        .await?;
    assert_eq!(removed.disposition, "removed");
    assert!(removed.removed && removed.switched && !removed.branch_deleted);
    assert!(!wt_path.exists());
    assert_eq!(
        git(repo.path(), &["stash", "list", "--format=%H"]),
        stash_ids
    );
    for (id, name) in stash_ids.lines().zip(["second", "first"]) {
        assert_eq!(
            git(repo.path(), &["show", &format!("{id}:src/lib.rs")]),
            format!("pub fn {name}() {{}}")
        );
    }
    assert_eq!(
        git(repo.path(), &["rev-parse", "refs/heads/feat-unmerged"]),
        expected_ref_oid
    );

    let default_state = runtime.workspace_state_result().await?;
    assert!(!default_state
        .execution_roots
        .iter()
        .any(|entry| entry.execution_root_id == wt_id));
    let state = runtime
        .workspace_state_result_with_options(crate::types::WorkspaceStateOptions {
            include_removed: true,
            ..Default::default()
        })
        .await?;
    let root = state
        .execution_roots
        .iter()
        .find(|entry| entry.execution_root_id == wt_id)
        .unwrap();
    assert!(root.removed_at.is_some());
    assert_eq!(
        root.worktree.as_ref().unwrap().availability,
        Some(WorktreeAvailability::Removed)
    );

    // Targeting the actively removed root path with ExecCommand fails explicitly with `removed` status.
    let stale_cmd_err = run_exec_command(&runtime, "pwd", Some(wt_path.display().to_string()))
        .await
        .unwrap_err();
    let stale_tool_err = tool_error_from_anyhow(&stale_cmd_err);
    assert_eq!(stale_tool_err.kind, "execution_root_unavailable");
    assert_eq!(
        stale_tool_err.details.as_ref().unwrap()["status"],
        "removed"
    );
    assert_eq!(
        stale_tool_err.details.as_ref().unwrap()["last_known_branch"],
        "feat-unmerged"
    );
    Ok(())
}

#[tokio::test]
async fn external_deleted_branch_does_not_guess_default_and_detach_boundary_holds() -> Result<()> {
    let (_home, _host, runtime) = host_backed_test_runtime().await;
    let repo = init_git_repo();
    let workspace = runtime
        .attach_workspace_path(repo.path().to_path_buf())
        .await?
        .workspace;
    let created = runtime
        .create_worktree_for_workspace(
            &workspace.workspace_id,
            "merged-and-deleted",
            "main",
            None,
            true,
            ExistingWorktreePolicy::Error,
            None,
        )
        .await?;
    let wt_path = created.worktree_path.unwrap();
    let wt_id = created.execution_root_id.unwrap();

    // Externally remove both worktree and branch (e.g., PR merged & branch deleted).
    git(
        repo.path(),
        &["worktree", "remove", wt_path.to_str().unwrap()],
    );
    git(repo.path(), &["branch", "-d", "merged-and-deleted"]);

    // Attempting continuation from the deleted branch fails explicitly instead of guessing `main`.
    let err = runtime
        .create_worktree_for_workspace(
            &workspace.workspace_id,
            "continue-from-deleted",
            "merged-and-deleted",
            None,
            true,
            ExistingWorktreePolicy::Error,
            None,
        )
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("does not resolve to a commit"),
        "unexpected error: {err}"
    );
    assert!(
        !git(repo.path(), &["branch", "--list", "continue-from-deleted"])
            .contains("continue-from-deleted")
    );

    // #3551 attach/detach permission boundaries remain intact:
    // agent_home cannot be detached; detaching project workspace switches to agent_home
    // and blocks subsequent CreateWorktree / RemoveWorktree until re-attached.
    assert!(runtime
        .detach_workspace_with_fallback(AGENT_HOME_WORKSPACE_ID)
        .await
        .is_err());
    let detached = runtime
        .detach_workspace_with_fallback(&workspace.workspace_id)
        .await?;
    assert!(detached.detached && detached.switched_to_agent_home);
    assert!(runtime
        .remove_registered_worktree(&wt_id, None, WorktreeBranchPolicy::Keep, None)
        .await
        .is_err());
    assert!(runtime
        .create_worktree_for_workspace(
            &workspace.workspace_id,
            "after-detach",
            "main",
            None,
            false,
            ExistingWorktreePolicy::Error,
            None,
        )
        .await
        .is_err());
    Ok(())
}

#[tokio::test]
async fn invalid_root_allows_inspect_detach_switch_keeps_selection_on_target_failure_and_protects_live_execution(
) -> Result<()> {
    let (_home, host, runtime) = host_backed_test_runtime().await;
    let repo = init_git_repo();
    let workspace = runtime
        .attach_workspace_path(repo.path().to_path_buf())
        .await?
        .workspace;

    // Create three worktrees:
    // - wt_moved: becomes active, then externally moved via `git worktree move`
    // - wt_replaced: externally removed and replaced with a plain directory (invalid switch target)
    // - wt_valid: stays healthy (valid switch target + live-execution protection test)
    let wt_moved_res = runtime
        .create_worktree_for_workspace(
            &workspace.workspace_id,
            "br-5842-moved",
            "main",
            None,
            true,
            ExistingWorktreePolicy::Error,
            None,
        )
        .await?;
    let wt_moved_id = wt_moved_res.execution_root_id.unwrap();
    let wt_moved_path = wt_moved_res.worktree_path.unwrap();
    let wt_moved_tip = wt_moved_res.branch_tip.unwrap();

    let wt_replaced_res = runtime
        .create_worktree_for_workspace(
            &workspace.workspace_id,
            "br-5842-replaced",
            "main",
            None,
            false,
            ExistingWorktreePolicy::Error,
            None,
        )
        .await?;
    let wt_replaced_id = wt_replaced_res.execution_root_id.unwrap();
    let wt_replaced_path = wt_replaced_res.worktree_path.unwrap();

    let wt_valid_res = runtime
        .create_worktree_for_workspace(
            &workspace.workspace_id,
            "br-5842-valid",
            "main",
            None,
            false,
            ExistingWorktreePolicy::Error,
            None,
        )
        .await?;
    let wt_valid_id = wt_valid_res.execution_root_id.unwrap();
    let wt_valid_path = wt_valid_res.worktree_path.unwrap();

    // Clear workspace_occupancies so inspect, switch, detach, and reconciliation are verified
    // without relying on occupancy rows.
    host.runtime_db().transaction(|tx| {
        tx.execute("DELETE FROM workspace_occupancies", [])?;
        Ok(())
    })?;

    // Externally move active worktree wt_moved and replace wt_replaced with a plain dir.
    let moved_dest = wt_moved_path.with_file_name("moved-target-5842");
    std::fs::write(wt_moved_path.join("moved-sentinel.txt"), "keep-me")?;
    git(
        repo.path(),
        &[
            "worktree",
            "move",
            wt_moved_path.to_str().unwrap(),
            moved_dest.to_str().unwrap(),
        ],
    );
    git(
        repo.path(),
        &["worktree", "remove", wt_replaced_path.to_str().unwrap()],
    );
    std::fs::create_dir_all(&wt_replaced_path)?;
    std::fs::write(wt_replaced_path.join("impostor.txt"), "keep-impostor")?;

    let active_on_moved = runtime.agent_state().await?.active_workspace_entry.unwrap();
    assert_eq!(active_on_moved.execution_root_id, wt_moved_id);

    // 1. Invalid root remains inspectable via GetWorkspaceState without mutating active projection.
    let inspected = runtime.workspace_state_result().await?;
    assert_eq!(
        runtime.agent_state().await?.active_workspace_entry.as_ref(),
        Some(&active_on_moved)
    );
    let moved_entry = inspected
        .execution_roots
        .iter()
        .find(|e| e.execution_root_id == wt_moved_id)
        .unwrap();
    let moved_wt = moved_entry.worktree.as_ref().unwrap();
    assert_eq!(
        moved_wt.availability,
        Some(WorktreeAvailability::Unavailable)
    );
    assert!(
        moved_wt
            .last_cleanup
            .as_ref()
            .and_then(|c| c.error.as_deref())
            .is_some_and(|err| err.starts_with("worktree_moved:")),
        "GetWorkspaceState must distinguish moved worktree: {:?}",
        moved_wt.last_cleanup
    );
    assert_eq!(moved_wt.branch.as_deref(), Some("br-5842-moved"));

    // 2. Project I/O on moved root refuses explicitly without following moved_dest or replaying in canonical/AgentHome.
    let exec_err = run_exec_command(&runtime, "pwd", None).await.unwrap_err();
    assert_unavailable_error(
        &exec_err,
        "unavailable",
        "worktree_moved",
        repo.path(),
        "br-5842-moved",
        &wt_moved_tip,
    );
    let patch_err = run_apply_patch(&runtime).await.unwrap_err();
    assert_unavailable_error(
        &patch_err,
        "unavailable",
        "worktree_moved",
        repo.path(),
        "br-5842-moved",
        &wt_moved_tip,
    );
    assert!(!moved_dest.join("probe_5184.txt").exists());
    assert!(!repo.path().join("probe_5184.txt").exists());
    assert!(!runtime.agent_home().join("probe_5184.txt").exists());
    assert_eq!(
        std::fs::read_to_string(moved_dest.join("moved-sentinel.txt"))?,
        "keep-me"
    );

    // 3. Switching from invalid root to an invalid target (replaced worktree) fails with target & recovery hint
    //    AND keeps the original selection unchanged.
    let bad_switch = runtime
        .switch_workspace_target(
            WorkspaceSwitchTarget::ExecutionRootId(wt_replaced_id.clone()),
            None,
        )
        .await
        .unwrap_err();
    let bad_tool_err = tool_error_from_anyhow(&bad_switch);
    assert_eq!(bad_tool_err.kind, "execution_root_unavailable");
    assert_eq!(
        bad_tool_err.details.as_ref().unwrap()["execution_root_id"],
        wt_replaced_id
    );
    assert_eq!(
        bad_tool_err.details.as_ref().unwrap()["reason"],
        "identity_mismatch"
    );
    assert!(bad_tool_err
        .recovery_hint
        .as_deref()
        .is_some_and(|h| h.contains("SwitchWorkspace") && h.contains("DetachWorkspace")));
    assert_eq!(
        runtime.agent_state().await?.active_workspace_entry.as_ref(),
        Some(&active_on_moved),
        "failed switch must preserve original selection"
    );

    // 4. Explicit switch from invalid root into a valid verified target succeeds.
    let switched = runtime
        .switch_workspace_target(
            WorkspaceSwitchTarget::ExecutionRootId(wt_valid_id.clone()),
            None,
        )
        .await?;
    assert_eq!(switched.disposition, "switched");
    assert_eq!(switched.execution_root_id, wt_valid_id);

    // 5. Original live execution stays protected across switching away AND external removal.
    let live_guard = runtime
        .admit_project_execution_root(
            None,
            Some(&wt_valid_path),
            true,
            "test_live_exec",
            crate::system::WorkspaceUsageIntent::Write,
        )
        .await?
        .expect("live execution guard admitted on wt_valid");
    // Switch away to canonical root while execution is still running on wt_valid.
    let to_canonical = runtime
        .switch_workspace_target(
            WorkspaceSwitchTarget::WorkspaceId(workspace.workspace_id.clone()),
            None,
        )
        .await?;
    assert_eq!(to_canonical.disposition, "switched");
    // Externally remove wt_valid while live_guard is still held.
    git(
        repo.path(),
        &["worktree", "remove", wt_valid_path.to_str().unwrap()],
    );
    let protected_report = host
        .reconcile_workspace_roots(workspace.workspace_id.clone(), true, "op".into())
        .await?;
    let valid_item = protected_report
        .roots
        .iter()
        .find(|r| r.execution_root_id == wt_valid_id)
        .unwrap();
    assert_eq!(
        valid_item.outcome,
        holon_domain::WorkspaceReconcileOutcome::Referenced,
        "live execution must protect original root even after switch-away"
    );
    assert!(host
        .runtime_db()
        .execution_root_entries()
        .get(&wt_valid_id)?
        .unwrap()
        .removed_at
        .is_none());
    // Once the live execution ends, explicit apply archives wt_valid cleanly.
    drop(live_guard);
    let archived_report = host
        .reconcile_workspace_roots(workspace.workspace_id.clone(), true, "op".into())
        .await?;
    let valid_after = archived_report
        .roots
        .iter()
        .find(|r| r.execution_root_id == wt_valid_id)
        .unwrap();
    assert_eq!(
        valid_after.outcome,
        holon_domain::WorkspaceReconcileOutcome::Archived
    );
    // Moved and replaced roots were NOT archived.
    assert!(host
        .runtime_db()
        .execution_root_entries()
        .get(&wt_moved_id)?
        .unwrap()
        .removed_at
        .is_none());
    assert!(host
        .runtime_db()
        .execution_root_entries()
        .get(&wt_replaced_id)?
        .unwrap()
        .removed_at
        .is_none());

    // 6. Detach on invalid root follows original detach rules (switches to agent_home, retains artifacts,
    //    and AgentHome remains non-detachable).
    let wt_detach_res = runtime
        .create_worktree_for_workspace(
            &workspace.workspace_id,
            "br-5842-detach",
            "main",
            None,
            true,
            ExistingWorktreePolicy::Error,
            None,
        )
        .await?;
    let wt_detach_path = wt_detach_res.worktree_path.unwrap();
    git(
        repo.path(),
        &["worktree", "remove", wt_detach_path.to_str().unwrap()],
    );
    assert!(runtime
        .detach_workspace_with_fallback(AGENT_HOME_WORKSPACE_ID)
        .await
        .is_err());
    let detached = runtime
        .detach_workspace_with_fallback(&workspace.workspace_id)
        .await?;
    assert!(detached.detached && detached.switched_to_agent_home);
    assert_eq!(
        runtime
            .agent_state()
            .await?
            .active_workspace_entry
            .unwrap()
            .workspace_id,
        crate::types::agent_home_workspace_id(&runtime.agent_id().await?)
    );
    assert!(
        !detached.retained_execution_roots.is_empty(),
        "detach must retain worktree registrations"
    );
    Ok(())
}

#[tokio::test]
async fn explicit_nonexistent_workdir_vs_unavailable_execution_root_boundaries() -> Result<()> {
    let (_home, _host, runtime) = host_backed_test_runtime().await;
    let repo = init_git_repo();
    let workspace = runtime
        .attach_workspace_path(repo.path().to_path_buf())
        .await?
        .workspace;

    // 1. Healthy linked worktree + explicit nonexistent workdir (absolute and relative)
    //    reports `workdir_not_found`, not `execution_root_unavailable`.
    let created = runtime
        .create_worktree_for_workspace(
            &workspace.workspace_id,
            "br-5919-healthy",
            "main",
            None,
            true,
            ExistingWorktreePolicy::Error,
            None,
        )
        .await?;
    let wt_path = created.worktree_path.unwrap();
    for explicit_missing in [
        wt_path
            .join("does")
            .join("not")
            .join("exist")
            .display()
            .to_string(),
        "does/not/exist".to_string(),
    ] {
        let err = run_exec_command(&runtime, "pwd", Some(explicit_missing))
            .await
            .unwrap_err();
        let tool_err = tool_error_from_anyhow(&err);
        assert_eq!(tool_err.kind, "workdir_not_found");
        assert!(
            tool_err
                .recovery_hint
                .as_deref()
                .is_some_and(|hint| hint.contains("existing directory")),
            "expected existing-directory recovery hint, got: {tool_err:?}"
        );
    }

    // 2. Healthy CanonicalRoot with a removed active cwd subdir:
    //    implicit cwd (workdir=None) still reports `execution_root_unavailable` (`cwd_unavailable`),
    //    while explicit nonexistent workdir reports `workdir_not_found`.
    let sub_cwd = repo.path().join("ephemeral_cwd");
    std::fs::create_dir_all(&sub_cwd)?;
    runtime
        .switch_workspace_target(
            WorkspaceSwitchTarget::WorkspaceId(workspace.workspace_id.clone()),
            Some(sub_cwd.clone()),
        )
        .await?;
    std::fs::remove_dir_all(&sub_cwd)?;

    let implicit_err = run_exec_command(&runtime, "pwd", None).await.unwrap_err();
    let implicit_tool_err = tool_error_from_anyhow(&implicit_err);
    assert_eq!(implicit_tool_err.kind, "execution_root_unavailable");
    assert_eq!(
        implicit_tool_err.details.as_ref().unwrap()["reason"],
        "cwd_unavailable"
    );

    let explicit_err = run_exec_command(
        &runtime,
        "pwd",
        Some(repo.path().join("missing_subdir").display().to_string()),
    )
    .await
    .unwrap_err();
    let explicit_tool_err = tool_error_from_anyhow(&explicit_err);
    assert_eq!(explicit_tool_err.kind, "workdir_not_found");

    // 3. Externally removed CanonicalRoot itself + explicit nonexistent workdir
    //    still reports `execution_root_unavailable` (`directory_missing`), not `workdir_not_found`.
    let canonical_root_path = repo.path().to_path_buf();
    std::fs::remove_dir_all(&canonical_root_path)?;
    let removed_root_err = run_exec_command(
        &runtime,
        "pwd",
        Some(
            canonical_root_path
                .join("missing_subdir")
                .display()
                .to_string(),
        ),
    )
    .await
    .unwrap_err();
    let removed_root_tool_err = tool_error_from_anyhow(&removed_root_err);
    assert_eq!(removed_root_tool_err.kind, "execution_root_unavailable");
    assert_eq!(
        removed_root_tool_err.details.as_ref().unwrap()["reason"],
        "directory_missing"
    );
    Ok(())
}
