use super::*;
use crate::types::{ActiveSkillRecord, SkillActivationSource, SkillActivationState};

#[tokio::test]
async fn cold_summary_releases_read_budget_on_corrupt_coverage_and_retry() -> Result<()> {
    let (_home, host) = test_host();
    let identity = host.ensure_default_agent_identity()?;
    let db = host.runtime_db();
    db.agent_states()
        .initialize_cold_for_fixture(&AgentState::new(&identity.agent_id), identity.incarnation)?;
    db.transaction(|tx| {
        assert_eq!(
            tx.execute(
                "UPDATE scheduling_domain_current SET revision=revision+1 WHERE agent_id=?1",
                [&identity.agent_id],
            )?,
            1
        );
        Ok(())
    })?;
    let observer = rusqlite::Connection::open(db.path())?;
    let version = || observer.pragma_query_value(None, "data_version", |r| r.get::<_, u64>(0));
    let available = || db.reader_pool_stats_for_tests().available_admission;
    let permits = available();
    let before = version()?;
    for _ in 0..2 {
        let error = host
            .acquire_cold_summary(&identity)
            .await
            .err()
            .context("corruption accepted")?;
        assert!(
            format!("{error:#}").contains("Scheduling coverage revision differs"),
            "{error:#}"
        );
        assert_eq!(available(), permits);
        assert_eq!(version()?, before);
    }
    db.transaction(|tx| {
        tx.execute(
            "UPDATE scheduling_domain_current SET revision=revision-1 WHERE agent_id=?1",
            [&identity.agent_id],
        )?;
        Ok(())
    })?;
    let before = version()?;
    for _ in 0..2 {
        drop(host.acquire_cold_summary(&identity).await?);
        assert_eq!(available(), permits);
        assert_eq!(version()?, before);
    }
    assert!(host
        .try_get_loaded_runtime(&identity.agent_id)
        .await
        .is_none());
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cold_summary_snapshot_allows_writes_and_rejects_replaced_owner() -> Result<()> {
    use std::{sync::mpsc, time::Duration};

    // Bound the *entire* writer including queue admission and commit. Five
    // seconds is the existing cold observer test bound and well below C7.
    const LIMIT: Duration = Duration::from_secs(5);
    for replace in [false, true] {
        let (_home, host) = test_host();
        let identity = host.ensure_default_agent_identity()?;
        let mut state = AgentState::new(&identity.agent_id);
        state.turn_index = 7;
        host.runtime_db()
            .agent_states()
            .upsert_for_fixture(&state)?;
        host.runtime_db().transaction(|tx| {
            tx.execute(
                "DELETE FROM scheduling_domain_current WHERE agent_id=?1",
                [&state.id],
            )?;
            Ok(())
        })?;
        let (ready, paused) = mpsc::channel();
        let mut readers = Vec::new();
        for _ in 0..2 {
            let host = host.clone();
            let ready = ready.clone();
            let agent = state.id.clone();
            readers.push(tokio::task::spawn_blocking(move || {
                crate::runtime_db::cold_summary::AFTER_TASKS.set(Some(Box::new(move || {
                    let (release, resume) = mpsc::channel();
                    ready.send(release).unwrap();
                    resume.recv_timeout(LIMIT * 3).unwrap();
                })));
                tokio::runtime::Handle::current().block_on(async {
                    host.local_agent_summary(&agent)
                        .await
                        .map(|s| s.agent.turn_index)
                })
            }));
        }
        drop(ready);
        let guards = [paused.recv_timeout(LIMIT)?, paused.recv_timeout(LIMIT)?];
        let writer = host.clone();
        tokio::time::timeout(
            LIMIT,
            tokio::task::spawn_blocking(move || {
                writer.append_agent_identity(&crate::types::AgentIdentityRecord::new(
                    "other-writer",
                    crate::types::AgentKind::Named,
                    crate::types::AgentVisibility::Public,
                    crate::types::AgentOwnership::SelfOwned,
                    crate::types::AgentProfilePreset::PublicNamed,
                    None,
                    None,
                ))
            }),
        )
        .await???;
        assert!(host.agent_identity_record("other-writer")?.is_some());
        // Change durable facts between Scheduling/Task and Work/Input. Without
        // one read transaction the domain State equality check would fail.
        state.turn_index = 8;
        host.runtime_db()
            .agent_states()
            .upsert_for_fixture(&state)?;
        let _successor = replace
            .then(|| {
                host.inner
                    .mutation_owners
                    .claim(&state.id, identity.incarnation)
            })
            .transpose()?;
        for release in guards {
            release.send(())?;
        }
        for reader in readers {
            match reader.await? {
                Ok(index) if !replace => assert_eq!(index, 7),
                Err(crate::host::PublicAgentError::Runtime(error)) if replace => {
                    assert!(
                        error
                            .downcast_ref::<crate::runtime_db::RuntimeDbRetryableError>()
                            .is_some(),
                        "{error:#}"
                    );
                }
                result => panic!("unexpected cold read: {result:?}"),
            }
        }
        assert_eq!(
            host.acquire_cold_summary(&identity).await?.state.turn_index,
            8
        );
        assert!(host.try_get_loaded_runtime(&state.id).await.is_none());
    }
    Ok(())
}

#[tokio::test]
async fn get_agent_reads_unloaded_peer_with_task_result_settlement() -> Result<()> {
    let (_home, host) = canonical_test_host();
    let caller = host.default_runtime().await?;
    let agent_id = "summary-peer";
    host.create_named_agent(agent_id, None).await?;
    let target = host.get_or_create_agent(agent_id).await?;
    let pause = target.pause_run_loop_for_monitor_test().await;
    let task = target
        .schedule_command_task(
            "Produce a task result".into(),
            crate::types::CommandTaskSpec {
                cmd: "printf summary-result".into(),
                workdir: None,
                shell: Some("sh".into()),
                login: false,
                tty: false,
                yield_time_ms: 100,
                max_output_tokens: None,
                accepts_input: false,
                terminal_reentry: true,
            },
            AuthorityClass::RuntimeInstruction,
        )
        .await?;
    let task = wait_for_terminal_task(&target, &task.id).await;
    assert_eq!(task.status, TaskStatus::Completed);
    let message_id = task
        .parent_message_id
        .as_deref()
        .context("task result message")?;
    let settlements = host.runtime_db().task_result_settlements();
    host.drain_runtime_incarnation(agent_id, None).await?;
    drop(pause);
    assert!(host.try_get_loaded_runtime(agent_id).await.is_none());
    let settlement = settlements
        .latest_for_message(message_id)?
        .context("task result settlement")?;
    let storage = host.agent_storage_read_only(agent_id)?;
    let queue = storage.latest_queue_entries()?;

    let call = crate::tool::ToolCall {
        id: "get-cold-peer".into(),
        name: "GetAgent".into(),
        input: json!({"agent_id": agent_id}),
    };
    let registry = crate::tool::ToolRegistry::new(caller.workspace_root());
    let (result, _) = registry
        .execute(
            &caller,
            caller.instance_agent_id(),
            &AuthorityClass::OperatorInstruction,
            &call,
        )
        .await?;
    assert_eq!(
        result.envelope.result.context("target summary")?["agent"]["identity"]["agent_id"],
        agent_id
    );
    assert!(host.try_get_loaded_runtime(agent_id).await.is_none());
    assert_eq!(storage.latest_queue_entries()?, queue);
    assert_eq!(
        settlements.latest_for_message(message_id)?,
        Some(settlement)
    );
    host.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn cold_summary_skills_uses_captured_state_without_state_sql() -> Result<()> {
    let (_home, host) = test_host();
    let identity = host.ensure_default_agent_identity()?;
    let identity_view = AgentIdentityView::from_record(&identity, &host.config().default_agent_id);
    let skill = host
        .agent_data_dir(&identity.agent_id)
        .join("skills/captured");
    std::fs::create_dir_all(&skill)?;
    std::fs::write(
        skill.join("SKILL.md"),
        "---\nname: captured\ndescription: captured State 汉🦀\n---\n",
    )?;
    let mut state = AgentState::new(&identity.agent_id);
    let view = host
        .operator_agent_skills_view_for_state(&identity_view, &state)
        .await?;
    let entry = view
        .discoverable_skills
        .iter()
        .find(|entry| entry.name == "captured")
        .context("fixture skill must be visible")?;
    state.active_skills.push(ActiveSkillRecord {
        skill_id: entry.skill_id.clone(),
        name: entry.name.clone(),
        path: entry.path.clone(),
        scope: entry.scope,
        agent_id: identity.agent_id.clone(),
        activation_source: SkillActivationSource::Explicit,
        activation_state: SkillActivationState::SessionActive,
        activated_at_turn: 7,
    });
    let expected = host
        .operator_agent_skills_view_for_state(&identity_view, &state)
        .await?;
    assert_eq!(expected.active_skills.len(), 1);
    host.runtime_db()
        .connection()?
        .execute_batch("ALTER TABLE agent_states RENAME TO cold_summary_skills_state_forbidden")?;
    let actual = host
        .operator_agent_skills_view_for_state(&identity_view, &state)
        .await?;
    assert_eq!(
        serde_json::to_value(&actual)?,
        serde_json::to_value(&expected)?
    );
    assert!(host.inner.runtimes.read().await.agents.is_empty());
    host.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn cold_summary_skills_rejects_foreign_state_before_registry() -> Result<()> {
    let (_home, host) = test_host();
    let identity = host.ensure_default_agent_identity()?;
    let identity = AgentIdentityView::from_record(&identity, &host.config().default_agent_id);
    let state = AgentState::new("foreign-skills");
    let registry = host.inner.skills_registry.write().await;
    let error = tokio::time::timeout(
        std::time::Duration::from_secs(1),
        host.operator_agent_skills_view_for_state(&identity, &state),
    )
    .await?
    .unwrap_err();
    assert_eq!(
        error.to_string(),
        "skills State differs from captured identity"
    );
    drop(registry);
    assert!(host.inner.runtimes.read().await.agents.is_empty());
    host.shutdown().await?;
    Ok(())
}
