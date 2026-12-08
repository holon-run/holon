use super::*;

#[tokio::test]
async fn operator_tree_uses_owned_entries_without_activation_and_retains_wire() -> Result<()> {
    let (_home, host) = host()?;
    let parent = register(&host, "owned-tree-parent", "missing-parent")?;
    let child = register(&host, "owned-tree-child", &parent.agent_id)?;
    for identity in [&parent, &child] {
        host.runtime_db()
            .agent_states()
            .initialize_cold_for_fixture(
                &AgentState::new(&identity.agent_id),
                identity.incarnation,
            )?;
    }
    let tree = host.operator_agent_tree().await?;
    let parent_node = tree
        .roots
        .iter()
        .find(|node| node.agent.identity.agent_id == parent.agent_id)
        .context("parent root")?;
    assert_eq!(parent_node.children.len(), 1);
    assert_eq!(
        parent_node.children[0].agent.identity.agent_id,
        child.agent_id
    );
    let expected = serde_json::to_value(&tree)?;
    assert!(host.inner.runtimes.read().await.agents.is_empty());
    let bytes = tree.into_json_bytes()?;
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&bytes)?,
        expected
    );
    drop(bytes);
    host.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn cold_summary_selected_domains_remain_pure_after_storage_is_denied() -> Result<()> {
    let (_home, host) = host()?;
    let identity = host.ensure_default_agent_identity()?;
    let state = AgentState::new(&identity.agent_id);
    host.runtime_db()
        .agent_states()
        .initialize_cold_for_fixture(&state, identity.incarnation)?;
    let read = host.acquire_cold_summary(&identity).await?;
    assert_eq!(read.state, state);
    assert!(read.read.is_some());
    assert!(read.projection().active_tasks.is_empty());
    assert!(host.inner.runtimes.read().await.agents.is_empty());
    {
        let connection = host.runtime_db().connection()?;
        connection.execute_batch(
            "ALTER TABLE tasks RENAME TO forbidden_cold_summary_tasks;
             ALTER TABLE wait_conditions RENAME TO forbidden_cold_summary_waits;
             ALTER TABLE briefs RENAME TO forbidden_cold_summary_briefs;",
        )?;
    }
    let observation = read.observability()?;
    assert!(observation.last_result_brief.is_none());
    drop(read);
    drop(observation);
    // Restore test schema for ordinary shutdown; pure conversion above never
    // obtained a database handle.
    host.runtime_db().connection()?.execute_batch(
        "ALTER TABLE forbidden_cold_summary_tasks RENAME TO tasks;
         ALTER TABLE forbidden_cold_summary_waits RENAME TO wait_conditions;
         ALTER TABLE forbidden_cold_summary_briefs RENAME TO briefs;",
    )?;
    host.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn no_state_summary_rejects_mixed_domain_before_decoding_giant_raw_body() -> Result<()> {
    let (_home, host) = host()?;
    let identity = host.ensure_default_agent_identity()?;
    let connection = host.runtime_db().connection()?;
    connection.execute(
        "INSERT INTO tasks(task_id,owner_agent_id,kind,status,revision,created_at,updated_at,payload_json)
         VALUES('unproved-no-state-task',?1,'command_task','running',1,'2026-10-22T00:00:00Z','2026-10-22T00:00:00Z',?2)",
        rusqlite::params![identity.agent_id, "not-json".repeat(128 * 1024)],
    )?;
    drop(connection);
    let error = match host.acquire_cold_summary(&identity).await {
        Ok(_) => anyhow::bail!("mixed NoState acquired Summary"),
        Err(error) => error,
    };
    assert!(
        format!("{error:#}").contains("NoState Summary has unproved tasks members"),
        "{error:#}"
    );
    assert!(host.inner.runtimes.read().await.agents.is_empty());
    assert!(host
        .runtime_db()
        .agent_states()
        .latest(&identity.agent_id)?
        .is_none());
    host.runtime_db().connection()?.execute(
        "DELETE FROM tasks WHERE task_id='unproved-no-state-task'",
        [],
    )?;
    host.shutdown().await?;
    Ok(())
}
