use super::*;
use crate::runtime::tests::support::{context_config, tempdir, StubProvider};

fn synchronous_runtime(id: &str, home: &Path) -> Result<RuntimeHandle> {
    let runtime = RuntimeHandle::new(
        id,
        home.to_path_buf(),
        None::<crate::types::WorkspaceEntry>,
        String::new(),
        Arc::new(StubProvider::new("unused")),
        id.into(),
        context_config(),
    )?;
    let mut config = (*runtime.inner.config_snapshot.load_full()).clone();
    config.user_home_dir = None;
    runtime.inner.config_snapshot.store(Arc::new(config));
    Ok(runtime)
}

async fn shared_inventory_runtimes() -> Result<(
    tempfile::TempDir,
    crate::host::RuntimeHost,
    RuntimeHandle,
    RuntimeHandle,
)> {
    let home = tempdir()?;
    std::fs::write(
        home.path().join("config.json"),
        r#"{"model":{"default":"openai/gpt-5.4"}}"#,
    )?;
    let mut config = crate::config::AppConfig::load_with_home(Some(home.path().to_path_buf()))?;
    config.user_home_dir = None;
    let host =
        crate::host::RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("unused")))?;
    let first = host.default_runtime().await?;
    first.await_initial_resources().await;
    host.create_named_agent("resource-inventory-peer", None)
        .await?;
    let second = host.get_or_create_agent("resource-inventory-peer").await?;
    second.await_initial_resources().await;
    Ok((home, host, first, second))
}

async fn wait_ready(runtime: &RuntimeHandle) -> Result<()> {
    tokio::time::timeout(Duration::from_secs(2), async {
        while runtime.inner.resources.registry.freshness()?
            != super::super::resource_observation::ResourceFreshness::Ready
        {
            tokio::task::yield_now().await;
        }
        Result::<()>::Ok(())
    })
    .await?
}

#[tokio::test]
async fn resource_revision_ready_notification_does_not_start_finite_refresh() -> Result<()> {
    let home = tempdir()?;
    let runtime = synchronous_runtime("ready-resource-notification", home.path())?;
    runtime.await_initial_resources().await;
    let refresh = runtime.inner.resources.refresh_lock.lock().await;
    let attempts = runtime.inner.resources.attempts.load(Ordering::Acquire);
    tokio::time::timeout(Duration::from_secs(2), runtime.ensure_context_resources()).await??;
    assert_eq!(
        runtime.inner.resources.attempts.load(Ordering::Acquire),
        attempts
    );
    drop(refresh);
    runtime.close_execution_admission();
    runtime.join_retiring_resources().await?;
    Ok(())
}

#[tokio::test]
async fn work_metadata_commit_preserves_the_ready_plan_observation() -> Result<()> {
    let home = tempdir()?;
    let runtime = synchronous_runtime("work-resource-source", home.path())?;
    runtime.await_initial_resources().await;
    let work = runtime
        .create_work_item(
            "original objective".into(),
            Some(crate::types::WorkItemPlanStatus::NeedsInput),
            None,
            Vec::new(),
        )
        .await?;
    let original = runtime.ensure_context_resources().await?;
    let owner = &runtime.inner.mutation_owner;
    let original_revision = owner
        .capture()?
        .unwrap()
        .work
        .as_ref()
        .unwrap()
        .coverage()
        .revision;
    let mut updated = work.clone();
    updated.objective = "refined objective".into();
    updated.revision += 1;
    runtime
        .update_work_item_record_expected(&updated, work.revision)
        .await?;
    let current_revision = owner
        .capture()?
        .unwrap()
        .work
        .as_ref()
        .unwrap()
        .coverage()
        .revision;
    assert!(current_revision > original_revision);

    let refresh = runtime.hold_resource_refresh_for_test().await?;
    let attempts = runtime.inner.resources.attempts.load(Ordering::Acquire);
    let retained =
        tokio::time::timeout(Duration::from_secs(2), runtime.ensure_context_resources()).await??;
    assert!(Arc::ptr_eq(&original, &retained));
    assert_eq!(
        runtime.inner.resources.attempts.load(Ordering::Acquire),
        attempts
    );
    drop(refresh);
    runtime.close_execution_admission();
    runtime.join_retiring_resources().await?;
    Ok(())
}

#[tokio::test]
async fn resource_retry_wait_debounces_refresh_and_recovers_missed_notifications() -> Result<()> {
    use futures_util::FutureExt;
    let home = tempdir()?;
    let runtime = synchronous_runtime("resource-retry-wait", home.path())?;
    while runtime.inner.notify.notified().now_or_never().is_some() {}
    tokio::time::pause();
    let delay = Duration::from_secs(1);
    let wait = runtime.wait_context_resource_retry(delay);
    tokio::pin!(wait);
    assert!(futures_util::poll!(&mut wait).is_pending());
    runtime.inner.resources.refresh_finished.notify_waiters();
    tokio::time::advance(Duration::from_millis(49)).await;
    assert!(futures_util::poll!(&mut wait).is_pending());
    tokio::time::advance(Duration::from_millis(2)).await;
    tokio::task::yield_now().await;
    assert!(futures_util::poll!(&mut wait).is_ready());

    // A refresh completed before registration must not park the queue forever.
    runtime.inner.resources.refresh_finished.notify_waiters();
    let wait = runtime.wait_context_resource_retry(delay);
    tokio::pin!(wait);
    assert!(futures_util::poll!(&mut wait).is_pending());
    tokio::time::advance(Duration::from_millis(999)).await;
    assert!(futures_util::poll!(&mut wait).is_pending());
    tokio::time::advance(Duration::from_millis(2)).await;
    tokio::task::yield_now().await;
    assert!(futures_util::poll!(&mut wait).is_ready());

    let wait = runtime.wait_context_resource_retry(delay);
    tokio::pin!(wait);
    assert!(futures_util::poll!(&mut wait).is_pending());
    runtime.inner.notify.notify_one();
    assert!(futures_util::poll!(&mut wait).is_ready());
    tokio::time::resume();
    runtime.close_execution_admission();
    runtime.join_retiring_resources().await?;
    Ok(())
}

fn change_inventory_skill(runtime: &RuntimeHandle, revision: &str) -> Result<()> {
    let skill = runtime
        .inner
        .storage
        .data_dir()
        .join("skills/resource-revision");
    std::fs::create_dir_all(&skill)?;
    std::fs::write(
        skill.join("SKILL.md"),
        format!("---\nname: resource-revision\ndescription: {revision}\n---\n{revision}\n"),
    )?;
    Ok(())
}

#[tokio::test]
async fn resource_revision_shared_inventory_conflict_reorders_without_business_wake() -> Result<()>
{
    let (_home, host, first, second) = shared_inventory_runtimes().await?;
    let inventory_before = host.skills_registry().read().await.clone();
    let first_pause = first.pause_next_resource_refresh();
    let second_pause = second.pause_next_resource_refresh();
    let second_before = second.inner.resources.attempts.load(Ordering::Acquire);
    let first_refresh = {
        let runtime = first.clone();
        tokio::spawn(async move { runtime.refresh_context_resources().await })
    };
    let second_refresh = {
        let runtime = second.clone();
        tokio::spawn(async move { runtime.refresh_context_resources().await })
    };
    tokio::time::timeout(Duration::from_secs(5), first_pause.wait()).await?;
    tokio::time::timeout(Duration::from_secs(5), second_pause.wait()).await?;
    for pause in [&first_pause, &second_pause] {
        assert!(pause
            .0
            .inventory_base
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .same_snapshot(&inventory_before));
    }
    change_inventory_skill(&first, "first publication changes the shared snapshot")?;
    first_pause.release();
    tokio::time::timeout(Duration::from_secs(5), first_refresh).await???;
    assert!(
        !host
            .skills_registry()
            .read()
            .await
            .same_snapshot(&inventory_before),
        "first publication must actually replace the shared inventory"
    );
    second_pause.release();
    tokio::time::timeout(Duration::from_secs(5), second_refresh).await???;
    assert_eq!(
        second.inner.resources.attempts.load(Ordering::Acquire),
        second_before + 2
    );
    second
        .preview_prompt(
            "after inventory conflict".into(),
            AuthorityClass::OperatorInstruction,
        )
        .await?;
    host.shutdown().await
}

#[tokio::test]
async fn resource_revision_observer_retries_after_inventory_write_lock_release() -> Result<()> {
    let (_home, host, first, _second) = shared_inventory_runtimes().await?;
    let inventory = host.skills_registry();
    let held = inventory.write().await;
    let before = first.inner.resources.attempts.load(Ordering::Acquire);
    first
        .inner
        .resources
        .registry
        .invalidate(ResourceInvalidation::ExplicitRefresh)?;
    first.inner.resources.notify();
    tokio::time::timeout(Duration::from_secs(2), async {
        while first.inner.resources.attempts.load(Ordering::Acquire) == before {
            tokio::task::yield_now().await;
        }
    })
    .await?;
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_ne!(
        first.inner.resources.registry.freshness()?,
        super::super::resource_observation::ResourceFreshness::Ready
    );
    drop(held);
    wait_ready(&first).await?;
    host.shutdown().await
}

#[test]
fn scheduler_defers_unclaimed_prompt_during_inventory_contention() -> Result<()> {
    use super::super::scheduler_executor::{RunLoopPoll, SchedulerDecisionExecutor};

    let home = tempdir()?;
    let runtime = synchronous_runtime("inventory-contention", home.path())?;
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            const STEP_TIMEOUT: Duration = Duration::from_secs(5);
            runtime.ensure_context_resources().await?;
            let message = runtime
                .enqueue(
                    MessageEnvelope::new(
                        runtime.instance_agent_id(),
                        MessageKind::OperatorPrompt,
                        MessageOrigin::Operator {
                            actor_id: Some("control".into()),
                            actor_display_name: None,
                        },
                        AuthorityClass::OperatorInstruction,
                        Priority::Normal,
                        MessageBody::Text {
                            text: "claim this".into(),
                        },
                    )
                    .with_admission(
                        MessageDeliverySurface::HttpControlPrompt,
                        AdmissionContext::ControlAuthenticated,
                    ),
                )
                .await?;
            let inventory = runtime.inner.resources.standalone_skills.clone();
            let resources = &runtime.inner.resources;
            let attempts = resources.attempts.load(Ordering::Acquire);
            let reads = resources.reads.load(Ordering::Acquire);
            resources
                .registry
                .invalidate(ResourceInvalidation::ExplicitRefresh)?;

            let executor = SchedulerDecisionExecutor::new(&runtime);
            // A writer prevents the snapshot read. A reader permits the
            // scan but prevents publication. Both must let the poll return
            // before the holder releases the inventory.
            for reading in [false, true] {
                let writer = if reading {
                    None
                } else {
                    Some(inventory.write().await)
                };
                let reader = if reading {
                    Some(inventory.read().await)
                } else {
                    None
                };
                let poll = tokio::time::timeout(STEP_TIMEOUT, executor.poll())
                    .await
                    .context("scheduler waited on the Skills inventory before Claim")??;
                assert!(matches!(poll, RunLoopPoll::ContextResourcesPending));
                assert_eq!(
                    runtime
                        .runtime_db()
                        .queue_entries()
                        .latest(&message.id)?
                        .unwrap()
                        .status,
                    QueueEntryStatus::Queued
                );
                assert!(runtime.agent_state().await?.current_run_id.is_none());
                assert!(!resources.refresh_in_flight.load(Ordering::Acquire));
                assert_eq!(
                    resources.attempts.load(Ordering::Acquire),
                    attempts + 1 + usize::from(reading)
                );
                assert_eq!(
                    resources.reads.load(Ordering::Acquire),
                    reads + usize::from(reading)
                );
                drop(writer);
                drop(reader);
            }

            let RunLoopPoll::Message(scheduled) =
                tokio::time::timeout(STEP_TIMEOUT, executor.poll()).await??
            else {
                panic!("the original prompt should be claimed when contention stops");
            };
            assert_eq!(scheduled.message.id, message.id);
            assert_eq!(
                runtime
                    .runtime_db()
                    .queue_entries()
                    .latest(&message.id)?
                    .unwrap()
                    .status,
                QueueEntryStatus::Dequeued
            );
            Ok(())
        })
}

#[tokio::test]
async fn resource_revision_continuous_snapshot_conflict_fails_after_one_reorder() -> Result<()> {
    let (_home, host, first, second) = shared_inventory_runtimes().await?;
    let before = second.inner.resources.attempts.load(Ordering::Acquire);
    let pause = second.pause_next_resource_refresh();
    let refresh = {
        let runtime = second.clone();
        tokio::spawn(async move { runtime.refresh_context_resources().await })
    };
    tokio::time::timeout(Duration::from_secs(5), pause.wait()).await?;
    let retry_pause = second.pause_next_resource_refresh();
    let inventory_before = host.skills_registry().read().await.clone();
    assert!(pause
        .0
        .inventory_base
        .lock()
        .unwrap()
        .as_ref()
        .unwrap()
        .same_snapshot(&inventory_before));
    change_inventory_skill(&first, "first conflict")?;
    first.refresh_context_resources().await?;
    assert!(
        !host
            .skills_registry()
            .read()
            .await
            .same_snapshot(&inventory_before),
        "first publication must actually replace the shared inventory"
    );
    pause.release();
    tokio::time::timeout(Duration::from_secs(5), retry_pause.wait()).await?;
    let inventory_before = host.skills_registry().read().await.clone();
    assert!(retry_pause
        .0
        .inventory_base
        .lock()
        .unwrap()
        .as_ref()
        .unwrap()
        .same_snapshot(&inventory_before));
    change_inventory_skill(&first, "second conflict has different bytes")?;
    first.refresh_context_resources().await?;
    assert!(!host
        .skills_registry()
        .read()
        .await
        .same_snapshot(&inventory_before));
    retry_pause.release();
    let error = tokio::time::timeout(Duration::from_secs(5), refresh)
        .await??
        .expect_err("the second snapshot conflict must not retry again");
    assert!(
        matches!(
            error.downcast_ref::<ResourceObservationError>(),
            Some(ResourceObservationError::InventorySnapshotChanged)
        ),
        "{error:#}"
    );
    assert_eq!(
        second.inner.resources.attempts.load(Ordering::Acquire),
        before + 2
    );
    assert_eq!(
        second.inner.resources.registry.freshness()?,
        super::super::resource_observation::ResourceFreshness::RefreshFailed
    );
    assert!(second.inner.resources.initial_done.load(Ordering::Acquire));
    let message = MessageEnvelope::new(
        second.agent_id().await?,
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "conflict must not fake Ready".into(),
        },
    );
    // Loaded capture observes the failed attempt; debug preparation may
    // explicitly start a new one and must not hide this rejection.
    assert!(tokio::time::timeout(
        Duration::from_secs(5),
        second.build_loaded_context_prompt(&message, None, None, false),
    )
    .await?
    .is_err());
    assert_eq!(
        second.inner.resources.attempts.load(Ordering::Acquire),
        before + 2
    );
    assert_eq!(
        second.inner.resources.registry.freshness()?,
        super::super::resource_observation::ResourceFreshness::RefreshFailed
    );
    tokio::time::timeout(
        Duration::from_secs(5),
        second.preview_prompt(
            "explicit preparation after conflict".into(),
            AuthorityClass::OperatorInstruction,
        ),
    )
    .await??;
    assert_eq!(
        second.inner.resources.registry.freshness()?,
        super::super::resource_observation::ResourceFreshness::Ready
    );
    host.shutdown().await
}

#[test]
fn resource_revision_close_unblocks_inventory_retry_without_unlock_or_business_event() -> Result<()>
{
    let home = tempdir()?;
    let runtime = synchronous_runtime("resource-close-inventory", home.path())?;
    tokio::runtime::Runtime::new()?.block_on(async {
        let inventory = runtime.inner.resources.standalone_skills.clone();
        let held = inventory.write().await;
        runtime.start_resource_worker()?;
        tokio::time::timeout(Duration::from_secs(2), async {
            while runtime.inner.resources.attempts.load(Ordering::Acquire) == 0 {
                tokio::task::yield_now().await;
            }
        })
        .await?;
        tokio::time::sleep(Duration::from_millis(20)).await;
        runtime.inner.resources.close();
        tokio::time::timeout(Duration::from_secs(2), runtime.await_initial_resources()).await?;
        tokio::time::timeout(Duration::from_secs(2), runtime.join_owned_mutations()).await??;
        assert_eq!(
            runtime.inner.resources.registry.freshness()?,
            super::super::resource_observation::ResourceFreshness::Closed
        );
        drop(held);
        Result::<()>::Ok(())
    })
}

#[tokio::test]
async fn resource_revision_cancelled_refresh_keeps_physical_worker_owned_until_exit() -> Result<()>
{
    let (_home, host, runtime, _second) = shared_inventory_runtimes().await?;
    let pause = runtime.pause_next_resource_refresh();
    let request = tokio::spawn({
        let runtime = runtime.clone();
        async move { runtime.refresh_context_resources().await }
    });
    tokio::time::timeout(Duration::from_secs(5), pause.wait()).await?;
    request.abort();
    let _ = request.await;
    let draining = tokio::spawn({
        let runtime = runtime.clone();
        async move { runtime.join_owned_mutations().await }
    });
    tokio::task::yield_now().await;
    assert!(!draining.is_finished());
    pause.release();
    tokio::time::timeout(Duration::from_secs(5), draining).await???;
    host.shutdown().await
}

#[test]
fn resource_revision_sync_constructor_starts_on_first_async_context() -> Result<()> {
    let home = tempdir()?;
    let runtime = synchronous_runtime("resource-sync-constructor", home.path())?;
    tokio::runtime::Runtime::new()?.block_on(async {
        let prompt = tokio::time::timeout(
            Duration::from_secs(2),
            runtime.preview_prompt("first context".into(), AuthorityClass::OperatorInstruction),
        )
        .await??;
        assert!(prompt._resource_read_material.is_some());
        runtime.join_owned_mutations().await
    })
}

#[test]
fn resource_revision_close_releases_every_initial_waiter() -> Result<()> {
    let home = tempdir()?;
    let runtime = synchronous_runtime("resource-close-initial", home.path())?;
    tokio::runtime::Runtime::new()?.block_on(async {
        let mut waits = Vec::new();
        for _ in 0..8 {
            let runtime = runtime.clone();
            waits.push(tokio::spawn(async move {
                runtime.await_initial_resources().await
            }));
        }
        tokio::task::yield_now().await;
        runtime.inner.resources.close();
        tokio::time::timeout(Duration::from_secs(2), async {
            for wait in waits {
                let _ = wait.await?;
            }
            Result::<()>::Ok(())
        })
        .await??;
        runtime.join_owned_mutations().await
    })
}

#[test]
fn resource_revision_concurrent_first_context_and_close_settle() -> Result<()> {
    let home = tempdir()?;
    let runtime = synchronous_runtime("resource-start-close-race", home.path())?;
    tokio::runtime::Runtime::new()?.block_on(async {
        let mut waits = Vec::new();
        for _ in 0..16 {
            let runtime = runtime.clone();
            waits.push(tokio::spawn(async move {
                runtime
                    .preview_prompt(
                        "first context race".into(),
                        AuthorityClass::OperatorInstruction,
                    )
                    .await
            }));
        }
        tokio::task::yield_now().await;
        runtime.inner.resources.close();
        tokio::time::timeout(Duration::from_secs(2), async {
            for wait in waits {
                let _ = wait.await?;
            }
            Result::<()>::Ok(())
        })
        .await??;
        runtime.join_owned_mutations().await
    })
}

#[tokio::test]
async fn initial_owner_busy_waits_for_release_before_publishing_readiness() -> Result<()> {
    let home = tempdir()?;
    let runtime = RuntimeHandle::new(
        "initial-resource-busy",
        home.path().to_path_buf(),
        None::<crate::types::WorkspaceEntry>,
        String::new(),
        Arc::new(StubProvider::new("unused")),
        "initial-resource-busy".into(),
        context_config(),
    )?;
    let mut config = (*runtime.inner.config_snapshot.load_full()).clone();
    config.user_home_dir = None;
    runtime.inner.config_snapshot.store(Arc::new(config));
    let checkpoint = runtime.pause_next_resource_refresh();
    let wake = ResourceOwnerWake(Arc::downgrade(&runtime.inner));
    tokio::time::timeout(Duration::from_secs(5), checkpoint.wait()).await?;
    let owner = runtime.inner.mutation_owner.try_reserve()?;
    checkpoint.release();
    tokio::time::timeout(Duration::from_secs(5), async {
        while !runtime.inner.resources.retry_owner.load(Ordering::Acquire) {
            tokio::task::yield_now().await;
        }
        let _refresh = runtime.inner.resources.refresh_lock.lock().await;
    })
    .await?;
    assert!(!runtime.inner.resources.initial_done.load(Ordering::Acquire));
    assert_eq!(
        runtime.inner.resources.registry.freshness()?,
        super::super::resource_observation::ResourceFreshness::Unobserved
    );
    drop(owner);
    drop(wake);
    tokio::time::timeout(Duration::from_secs(5), runtime.await_initial_resources()).await?;
    assert_eq!(
        runtime.inner.resources.registry.freshness()?,
        super::super::resource_observation::ResourceFreshness::Ready
    );
    runtime.join_owned_mutations().await?;
    Ok(())
}

#[test]
fn explicit_preparation_owner_busy_waits_or_closes_without_refresh_lock() -> Result<()> {
    for close in [false, true] {
        let home = tempdir()?;
        let runtime = synchronous_runtime("explicit-resource-busy", home.path())?;
        tokio::runtime::Runtime::new()?.block_on(async {
            let checkpoint = runtime.pause_next_resource_refresh();
            let request = tokio::spawn({
                let runtime = runtime.clone();
                async move { runtime.ensure_context_resources().await }
            });
            tokio::time::timeout(Duration::from_secs(5), checkpoint.wait()).await?;
            let mut owner = Some(runtime.inner.mutation_owner.try_reserve()?);
            checkpoint.release();
            tokio::time::timeout(Duration::from_secs(5), async {
                while !runtime.inner.resources.retry_owner.load(Ordering::Acquire) {
                    tokio::task::yield_now().await;
                }
                let _refresh = runtime.inner.resources.refresh_lock.lock().await;
            })
            .await?;
            assert!(
                !request.is_finished(),
                "owner contention must not abort preparation"
            );
            assert_eq!(runtime.inner.resources.attempts.load(Ordering::Acquire), 1);
            assert_eq!(
                runtime.inner.resources.registry.freshness()?,
                super::super::resource_observation::ResourceFreshness::Unobserved
            );
            if close {
                runtime.inner.resources.close();
            } else {
                drop(owner.take());
            }
            let result = tokio::time::timeout(Duration::from_secs(5), request).await??;
            if close {
                assert!(matches!(
                    result
                        .err()
                        .and_then(|error| { error.downcast::<ResourceObservationError>().ok() }),
                    Some(ResourceObservationError::NotReady(
                        super::super::resource_observation::ResourceFreshness::Closed
                    ))
                ));
            } else {
                result?;
                assert_eq!(runtime.inner.resources.attempts.load(Ordering::Acquire), 1);
                assert_eq!(runtime.inner.resources.reads.load(Ordering::Acquire), 1);
                assert_eq!(
                    runtime.inner.resources.registry.freshness()?,
                    super::super::resource_observation::ResourceFreshness::Ready
                );
            }
            drop(owner);
            runtime.join_owned_mutations().await
        })?;
    }
    Ok(())
}

#[test]
fn resource_revision_cleanup_fences_unpolled_supervisor() -> Result<()> {
    let home = tempdir()?;
    let runtime = synchronous_runtime("resource-cleanup-unpolled", home.path())?;
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            let mut refresh = Box::pin(runtime.run_context_resource_refresh(false));
            std::future::poll_fn(|cx| {
                assert!(std::future::Future::poll(refresh.as_mut(), cx).is_pending());
                std::task::Poll::Ready(())
            })
            .await;
            // Current-thread execution has registered but not polled the task.
            assert!(!runtime
                .inner
                .resources
                .refresh_in_flight
                .load(Ordering::Acquire));
            assert!(runtime.inner.resources.refresh_lock.try_lock().is_ok());
            assert!(runtime.resource_refresh_pending());
            let error = runtime.quiesce_resource_refresh().err().unwrap();
            assert!(error.to_string().contains("resource_refresh_exit_pending"));
            drop(refresh);
            tokio::time::timeout(Duration::from_secs(5), runtime.join_owned_mutations()).await??;
            Ok(())
        })
}

#[test]
fn resource_revision_cleanup_waits_for_supervisor_exit_after_admission_release() -> Result<()> {
    let home = tempdir()?;
    let runtime = synchronous_runtime("resource-cleanup-exit", home.path())?;
    tokio::runtime::Runtime::new()?.block_on(async {
        let admission = runtime
            .inner
            .resources
            .refresh_admission
            .clone()
            .read_owned()
            .await;
        let (released, released_wait) = tokio::sync::oneshot::channel();
        let (exit, exit_wait) = tokio::sync::oneshot::channel();
        runtime.spawn_owned_resource_refresh(async move {
            drop(admission);
            let _ = released.send(());
            let _ = exit_wait.await;
        })?;
        tokio::time::timeout(Duration::from_secs(5), released_wait).await??;
        assert!(runtime
            .inner
            .resources
            .refresh_admission
            .try_write()
            .is_ok());
        assert!(runtime.inner.resources.refresh_lock.try_lock().is_ok());
        assert!(runtime.resource_refresh_pending());
        let error = runtime.quiesce_resource_refresh().err().unwrap();
        assert!(error.to_string().contains("resource_refresh_exit_pending"));
        assert!(!runtime.inner.mutation_tasks.lock().unwrap().all_finished());
        let _ = exit.send(());
        tokio::time::timeout(Duration::from_secs(5), runtime.join_owned_mutations()).await??;
        assert!(runtime.quiesce_resource_refresh().is_ok());
        Ok(())
    })
}

#[test]
fn resource_revision_cleanup_rejection_reopens_refresh_admission() -> Result<()> {
    let home = tempdir()?;
    let runtime = synchronous_runtime("resource-cleanup-admission", home.path())?;
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            let cleanup = runtime.quiesce_resource_refresh()?;
            let mut refresh = Box::pin(runtime.run_context_resource_refresh(false));
            std::future::poll_fn(|cx| {
                assert!(std::future::Future::poll(refresh.as_mut(), cx).is_pending());
                std::task::Poll::Ready(())
            })
            .await;
            assert!(runtime.inner.mutation_tasks.lock().unwrap().all_finished());
            assert_eq!(runtime.inner.resources.attempts.load(Ordering::Acquire), 0);
            drop(cleanup);
            tokio::time::timeout(Duration::from_secs(5), refresh).await??;
            assert_eq!(runtime.inner.resources.reads.load(Ordering::Acquire), 1);
            runtime.join_owned_mutations().await
        })
}

#[test]
fn resource_revision_fifo_owner_handoff_joins_one_physical_candidate() -> Result<()> {
    let home = tempdir()?;
    let runtime = synchronous_runtime("resource-fifo-publication", home.path())?;
    tokio::runtime::Runtime::new()?.block_on(async {
        let pause = runtime.pause_next_resource_refresh();
        let first = tokio::spawn({
            let runtime = runtime.clone();
            async move { runtime.ensure_context_resources().await }
        });
        tokio::time::timeout(Duration::from_secs(5), pause.wait()).await?;
        let second = tokio::spawn({
            let runtime = runtime.clone();
            async move { runtime.ensure_context_resources().await }
        });
        tokio::time::timeout(Duration::from_secs(5), async {
            while runtime.inner.resources.flight_waits.load(Ordering::Acquire) == 0 {
                tokio::task::yield_now().await;
            }
        })
        .await?;
        let held = runtime.inner.mutation_owner.try_reserve()?;
        let (queued, queued_wait) = tokio::sync::oneshot::channel();
        let (acquired, acquired_wait) = tokio::sync::oneshot::channel();
        let (release, released) = tokio::sync::oneshot::channel();
        let competitor = tokio::spawn({
            let runtime = runtime.clone();
            async move {
                let reserve = runtime.inner.mutation_owner.reserve();
                tokio::pin!(reserve);
                std::future::poll_fn(|cx| {
                    assert!(std::future::Future::poll(reserve.as_mut(), cx).is_pending());
                    std::task::Poll::Ready(())
                })
                .await;
                let _ = queued.send(());
                let _owner = reserve.await?;
                let _ = acquired.send(());
                let _ = released.await;
                Result::<()>::Ok(())
            }
        });
        tokio::time::timeout(Duration::from_secs(5), queued_wait).await??;
        pause.release();
        tokio::time::timeout(Duration::from_secs(5), async {
            while !runtime.inner.resources.retry_owner.load(Ordering::Acquire) {
                tokio::task::yield_now().await;
            }
            let _io = runtime.inner.resources.refresh_lock.lock().await;
        })
        .await?;
        assert!(runtime.resource_refresh_pending());
        let error = runtime.quiesce_resource_refresh().err().unwrap();
        assert!(error.to_string().contains("resource_refresh_exit_pending"));
        assert!(!first.is_finished() && !second.is_finished());
        assert_eq!(runtime.inner.resources.reads.load(Ordering::Acquire), 1);
        drop(held);
        tokio::time::timeout(Duration::from_secs(5), acquired_wait).await??;
        assert!(!first.is_finished() && !second.is_finished());
        let _ = release.send(());
        let first = tokio::time::timeout(Duration::from_secs(5), first).await???;
        let second = tokio::time::timeout(Duration::from_secs(5), second).await???;
        tokio::time::timeout(Duration::from_secs(5), competitor).await???;
        assert!(Arc::ptr_eq(&first, &second));
        assert_eq!(runtime.inner.resources.reads.load(Ordering::Acquire), 1);
        assert_eq!(runtime.inner.resources.attempts.load(Ordering::Acquire), 1);
        runtime.join_owned_mutations().await?;
        assert!(!runtime.resource_refresh_pending());
        Ok(())
    })
}

#[test]
fn resource_revision_cancelled_candidate_stays_owned_until_close_releases_budget() -> Result<()> {
    let home = tempdir()?;
    let runtime = synchronous_runtime("resource-cancelled-publication", home.path())?;
    tokio::runtime::Runtime::new()?.block_on(async {
        let pause = runtime.pause_next_resource_refresh();
        let request = tokio::spawn({
            let runtime = runtime.clone();
            async move { runtime.ensure_context_resources().await }
        });
        tokio::time::timeout(Duration::from_secs(5), pause.wait()).await?;
        let held = runtime.inner.mutation_owner.try_reserve()?;
        pause.release();
        tokio::time::timeout(Duration::from_secs(5), async {
            while !runtime.inner.resources.retry_owner.load(Ordering::Acquire) {
                tokio::task::yield_now().await;
            }
            let _io = runtime.inner.resources.refresh_lock.lock().await;
        })
        .await?;
        request.abort();
        assert!(request.await.unwrap_err().is_cancelled());
        assert!(runtime.resource_refresh_pending());
        runtime.inner.resources.close();
        tokio::time::timeout(Duration::from_secs(5), async {
            while runtime.resource_refresh_pending() {
                tokio::task::yield_now().await;
            }
        })
        .await?;
        assert!(!runtime.resource_refresh_pending());
        assert_eq!(runtime.inner.resources.reads.load(Ordering::Acquire), 1);
        // Full shutdown reconciles posture under the owner, unlike candidate exit.
        drop(held);
        tokio::time::timeout(Duration::from_secs(5), runtime.join_owned_mutations()).await??;
        Ok(())
    })
}

#[test]
fn typed_source_change_survives_the_refresh_failure_projection() {
    let failure: anyhow::Error = ResourceObservationError::SourceChanged.into();
    assert!(matches!(
        RefreshFailure::from_error(&failure),
        RefreshFailure::SourceChanged
    ));
    let projected = RefreshFailure::SourceChanged.error();
    assert!(matches!(
        projected.downcast_ref::<ResourceObservationError>(),
        Some(ResourceObservationError::SourceChanged)
    ));
    // A wrapped failure keeps its type for the preparation paths.
    let wrapped = failure.context("summary capture");
    assert!(is_resource_preparation_conflict(&wrapped));
    assert!(matches!(
        RefreshFailure::from_error(&wrapped),
        RefreshFailure::SourceChanged
    ));
    // Every other failure stays opaque and fail-closed.
    assert!(matches!(
        RefreshFailure::from_error(&anyhow!("context resource refresh failed")),
        RefreshFailure::Other
    ));
    assert!(!is_resource_preparation_conflict(&anyhow!(
        "context resource refresh failed"
    )));
}
