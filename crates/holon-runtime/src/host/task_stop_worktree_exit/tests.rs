use super::*;
use crate::runtime::resident_input_evidence::InputEvidenceScope;
fn host() -> (tempfile::TempDir, RuntimeHost) {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(
        home.path().join("config.json"),
        r#"{"model":{"default":"openai/gpt-5.4"}}"#,
    )
    .unwrap();
    let mut config = crate::config::AppConfig::load_with_home(Some(home.path().into())).unwrap();
    config.user_home_dir = Some(home.path().into());
    let host = RuntimeHost::new_with_provider(
        config,
        Arc::new(crate::provider::StubProvider::new("done")),
    )
    .unwrap();
    host.ensure_default_agent_identity().unwrap();
    (home, host)
}
async fn loaded(host: &RuntimeHost, id: &str) -> Result<(RuntimeHandle, InputEvidenceScope)> {
    host.create_named_agent(id, None).await?;
    let runtime = host.get_public_agent(id).await?;
    runtime.wait_for_bootstrap().await?;
    let scope = InputEvidenceScope {
        agent_id: id.into(),
        identity_incarnation: runtime.instance_incarnation(),
    };
    Ok((runtime, scope))
}

#[tokio::test]
async fn task_worktree_fence_blocks_new_admission_and_drains_existing_lease() -> Result<()> {
    use crate::runtime_db::task_worktree_settlement::{
        TaskWorktreeIntentWrite, TaskWorktreeSettlementBinding,
    };
    let (_home, host) = host();
    let (runtime, scope) = loaded(&host, "fleet-worktree").await?;
    let lease = runtime.execution_admission_lease()?;
    let binding = TaskWorktreeSettlementBinding {
        parent_id: "parent".into(),
        parent_incarnation: 1,
        task_id: "task-worktree-fleet".into(),
        child_id: scope.agent_id.clone(),
        child_incarnation: scope.identity_incarnation,
        execution_root_id: "root-worktree-fleet".into(),
        nonce: uuid::Uuid::new_v4(),
    };
    assert_eq!(
        host.runtime_db()
            .task_worktree_settlements()
            .write_intent(&binding)?,
        TaskWorktreeIntentWrite::Inserted
    );
    assert!(runtime.execution_admission_lease().is_err());
    let mut drain =
        Box::pin(host.drain_task_worktree_child(&scope.agent_id, scope.identity_incarnation));
    tokio::select! {
        result = &mut drain => panic!("drain returned with an outstanding lease: {result:?}"),
        result = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while runtime.accepts_execution_admission() {
                tokio::task::yield_now().await;
            }
        }) => result?,
    }
    // After closing local admission, a second poll must still not settle.
    // The outstanding pre-fence lease is released only after this check.
    tokio::select! {
        biased;
        result = &mut drain => panic!("drain returned before releasing the lease: {result:?}"),
        _ = std::future::ready(()) => {}
    }
    drop(lease);
    assert!(tokio::time::timeout(std::time::Duration::from_secs(5), drain).await??);
    assert!(host.get_public_agent(&scope.agent_id).await.is_err());
    host.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn actual_host_complete_fleet_rejects_subset_and_changed_registration_revision() -> Result<()>
{
    let (_home, host) = host();
    let (runtime, scope) = loaded(&host, "fleet-exact").await?;
    let id = runtime.original_process_registry_id();
    // Existing agents + unloading inventories may temporarily name one
    // instance twice. They must retain one original UUID, not two epochs.
    {
        let mut registry = host.inner.runtimes.write().await;
        let entry = registry.agents.get(&scope.agent_id).unwrap();
        let (generation, runtime, abort, phase) = (
            entry.generation,
            entry.runtime.clone(),
            entry.task.abort_handle(),
            entry.phase.clone(),
        );
        registry.unloading_mutations.insert(generation, runtime);
        registry.unloading_exits.insert(generation, (abort, phase));
    }
    let mut complete = host
        .drain_original_task_stop_child_producers(&scope)
        .await?
        .expect("actual closed fleet");
    assert_eq!(complete.expected.len(), 1);
    assert_eq!(complete.instances.len(), 1);
    assert!(complete.is_exact_complete());
    let original = complete.instances.remove(&id).unwrap();
    assert!(
        !complete.is_exact_complete(),
        "a supplied partial cap set cannot certify the frozen complete inventory"
    );
    complete.instances.insert(id, original);
    *complete.expected.get_mut(&id).unwrap() += 1;
    assert!(
        !complete.is_exact_complete(),
        "same UUID with a changed producer frontier is not the original set"
    );
    drop(complete);
    host.shutdown().await?;
    Ok(())
}
#[tokio::test]
async fn original_inflight_instance_is_retained_and_only_exact_retry_can_complete() -> Result<()> {
    let (_home, host) = host();
    let (runtime, scope) = loaded(&host, "fleet-inflight").await?;
    let id = runtime.original_process_registry_id();
    let original_admission = runtime.execution_admission_lease()?;
    assert!(host
        .drain_original_task_stop_child_producers(&scope)
        .await?
        .is_none());
    assert!(host
        .inner
        .runtimes
        .read()
        .await
        .unloading_mutations
        .values()
        .any(|r| r.original_process_registry_id() == id));
    {
        let mut limits = crate::config::StateMemoryLimits::default();
        limits.record_limit = 1;
        let limited =
            crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger::new(limits)?;
        let registry = host.inner.runtimes.read().await;
        registry.validate_retiring_process_instance_budget(
            &scope.agent_id,
            scope.identity_incarnation,
            &limited,
        )?;
        assert!(
            registry
                .unloading_mutations
                .values()
                .any(|r| r.original_process_registry_id() == id),
            "a structural gate cannot drop old responsibility"
        );
    }
    drop(original_admission);
    let complete = host
        .drain_original_task_stop_child_producers(&scope)
        .await?
        .expect("same original instance is now quiescent");
    assert!(complete.is_exact_complete());
    assert_eq!(complete.expected.len(), 1);
    assert!(complete.expected.contains_key(&id));
    assert!(!host
        .inner
        .runtimes
        .read()
        .await
        .unloading_mutations
        .values()
        .any(|r| r.original_process_registry_id() == id));
    drop(complete);
    host.shutdown().await?;
    Ok(())
}
#[tokio::test]
async fn missing_or_foreign_incarnation_fleet_never_proves_an_empty_child() -> Result<()> {
    let (_home, host) = host();
    let (runtime, scope) = loaded(&host, "fleet-current").await?;
    let foreign = InputEvidenceScope {
        agent_id: scope.agent_id.clone(),
        identity_incarnation: scope.identity_incarnation + 1,
    };
    assert!(host
        .drain_original_task_stop_child_producers(&foreign)
        .await?
        .is_none());
    assert!(host
        .drain_original_task_stop_child_producers(&InputEvidenceScope {
            agent_id: "no-original-runtime".into(),
            identity_incarnation: 1
        })
        .await?
        .is_none());
    assert!(runtime.accepts_execution_admission());
    assert!(host
        .inner
        .runtimes
        .read()
        .await
        .agents
        .contains_key(&scope.agent_id));
    host.shutdown().await?;
    Ok(())
}
#[tokio::test]
async fn ordinary_unload_preserves_unknown_process_instance_in_existing_inventory() -> Result<()> {
    let (_home, host) = host();
    let (runtime, scope) = loaded(&host, "fleet-release").await?;
    let id = runtime.original_process_registry_id();
    let admission = runtime.execution_admission_lease()?;
    host.drain_retired_runtime(&scope.agent_id, scope.identity_incarnation)
        .await?;
    assert!(host
        .inner
        .runtimes
        .read()
        .await
        .unloading_mutations
        .values()
        .any(|r| r.original_process_registry_id() == id));
    drop(admission);
    host.drain_retired_runtime(&scope.agent_id, scope.identity_incarnation)
        .await?;
    assert!(!host
        .inner
        .runtimes
        .read()
        .await
        .unloading_mutations
        .values()
        .any(|r| r.original_process_registry_id() == id));
    host.shutdown().await?;
    Ok(())
}
