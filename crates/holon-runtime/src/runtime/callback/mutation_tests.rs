use super::*;
use crate::runtime::tests::support::context_config;
use tempfile::tempdir;

#[tokio::test]
async fn foreign_external_trigger_rejected_without_wake_or_descriptor_mutation() {
    let home = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        home.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(crate::provider::StubProvider::new("unused")),
        "default".into(),
        context_config(),
    )
    .unwrap();
    let (descriptor, _, _) = runtime
        .inner
        .runtime_db
        .external_triggers()
        .ensure_default_for_agent(
            "foreign",
            CallbackDeliveryMode::WakeHint,
            runtime.now(),
            crate::ids::external_trigger_id(),
            generate_callback_token(),
        )
        .unwrap();
    let previous_state = runtime.agent_state().await.unwrap();
    assert!(runtime
        .revoke_external_trigger(&descriptor.external_trigger_id)
        .await
        .is_err());
    assert!(runtime
        .deliver_callback(
            &descriptor.external_trigger_id,
            CallbackDeliveryPayload {
                body: None,
                content_type: None,
                correlation_id: None,
                causation_id: None,
            },
        )
        .await
        .is_err());
    assert_eq!(
        runtime
            .inner
            .runtime_db
            .external_triggers()
            .latest(&descriptor.external_trigger_id)
            .unwrap()
            .unwrap(),
        descriptor
    );
    assert_eq!(runtime.agent_state().await.unwrap(), previous_state);
    assert!(runtime.inner.agent.lock().await.queue.is_empty());
    assert!(runtime
        .storage()
        .read_recent_messages(10)
        .unwrap()
        .is_empty());
}
#[tokio::test]
async fn actual_trigger_producers_ack_scheduling_without_new_dispatch_or_message() -> Result<()> {
    let home = tempdir()?;
    let workspace = tempdir()?;
    let runtime = RuntimeHandle::new(
        "default",
        home.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(crate::provider::StubProvider::new("unused")),
        "default".into(),
        context_config(),
    )?;
    let before = runtime.agent_state().await?;
    let first = runtime
        .ensure_default_external_ingress(CallbackDeliveryMode::WakeHint)
        .await?;
    let db = runtime.runtime_db();
    // #4708: trigger producers ack scheduling membership in the published
    // coverage; the retired alias face no longer records it.
    let active_triggers = || -> Result<Vec<String>> {
        let raw: String = db.transaction(|tx| {
            Ok(tx.query_row(
                "SELECT coverage_json FROM scheduling_domain_current WHERE agent_id=?1",
                ["default"],
                |row| row.get(0),
            )?)
        })?;
        let coverage: crate::runtime::resident_scheduling::SchedulingCoverage =
            serde_json::from_str(&raw)?;
        Ok(coverage
            .active_triggers
            .into_iter()
            .map(|key| key.id)
            .collect())
    };
    let writer_state = db.reader_pool_writer_weak_for_tests().upgrade().unwrap();
    let root = runtime.inner.mutation_owner.capture()?.unwrap();
    let tickets = writer_state.write_channel_admissions_for_tests()?;
    let noop = runtime
        .ensure_default_external_ingress(CallbackDeliveryMode::EnqueueMessage)
        .await?;
    assert_eq!(first, noop);
    assert_eq!(writer_state.write_channel_admissions_for_tests()?, tickets);
    assert_eq!(
        runtime.inner.mutation_owner.capture()?.unwrap().token,
        root.token
    );
    let reset = runtime.reset_external_trigger().await?;
    assert_ne!(first.external_trigger_id, reset.external_trigger_id);
    assert_ne!(first.trigger_url, reset.trigger_url);
    assert_eq!(
        runtime
            .ensure_default_external_ingress(CallbackDeliveryMode::WakeHint)
            .await?,
        reset
    );
    // The revoked predecessor loses its published membership at once;
    // only the reset trigger stays an active scheduling member.
    assert_eq!(active_triggers()?, vec![reset.external_trigger_id.clone()]);
    assert_eq!(
        runtime
            .inner
            .runtime_db
            .external_triggers()
            .latest(&first.external_trigger_id)?
            .unwrap()
            .status,
        ExternalTriggerStatus::Revoked
    );
    let revoked = runtime
        .revoke_external_trigger(&reset.external_trigger_id)
        .await?;
    assert_eq!(revoked.status, ExternalTriggerStatus::Revoked);
    let after = runtime.agent_state().await?;
    assert_eq!(before.current_run_id, after.current_run_id);
    assert_eq!(before.current_turn_id, after.current_turn_id);
    assert_eq!(
        before.current_execution_binding,
        after.current_execution_binding
    );
    assert_eq!(before.turn_index, after.turn_index);
    assert!(runtime.inner.agent.lock().await.queue.is_empty());
    assert!(runtime.storage().read_recent_messages(10)?.is_empty());
    let (receipts, starts, triggers): (usize, usize, usize) =
        runtime.inner.runtime_db.transaction(|tx| {
            Ok(tx.query_row(
            "SELECT (SELECT COUNT(*) FROM input_mutation_receipts WHERE family='external_trigger'),
                (SELECT COUNT(*) FROM dispatch_memory_checkpoints),
                (SELECT COUNT(*) FROM external_triggers)",
            [],|row|Ok((row.get(0)?,row.get(1)?,row.get(2)?)))?)
        })?;
    assert_eq!(receipts, 3);
    assert_eq!(starts, 0);
    assert_eq!(triggers, 2);
    // Both triggers end revoked, so the published coverage keeps no
    // active scheduling member (#4708 replaced the alias ledger).
    assert_eq!(active_triggers()?, Vec::<String>::new());
    Ok(())
}

#[tokio::test]
async fn existing_default_ingress_reads_while_the_writer_is_held() -> Result<()> {
    let home = tempdir()?;
    let workspace = tempdir()?;
    let runtime = RuntimeHandle::new(
        "default",
        home.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(crate::provider::StubProvider::new("unused")),
        "default".into(),
        context_config(),
    )?;
    let first = runtime
        .default_external_trigger(CallbackDeliveryMode::WakeHint)
        .await?;
    let db = runtime.runtime_db().clone();
    let (held, entered) = std::sync::mpsc::channel();
    let (release, wait_for_release) = std::sync::mpsc::channel();
    let timeout = std::time::Duration::from_secs(10);
    let writer = std::thread::spawn(move || {
        db.transaction(|_| {
            held.send(())?;
            wait_for_release.recv_timeout(timeout)?;
            Ok(())
        })
    });
    entered.recv_timeout(timeout)?;
    let existing = runtime
        .default_external_trigger(CallbackDeliveryMode::WakeHint)
        .await;
    let released = release.send(());
    writer.join().expect("writer thread panicked")?;
    released?;
    assert_eq!(existing?, first);

    runtime.control(crate::types::ControlAction::Stop).await?;
    assert!(runtime
        .default_external_trigger(CallbackDeliveryMode::WakeHint)
        .await
        .is_err());
    Ok(())
}
