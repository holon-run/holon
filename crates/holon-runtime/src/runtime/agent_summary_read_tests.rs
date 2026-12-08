use super::*;
use crate::runtime::tests::support::{
    context_config, isolate_test_user_home, tempdir, StubProvider,
};

fn runtime(home: &std::path::Path) -> Result<RuntimeHandle> {
    let runtime = RuntimeHandle::new(
        "summary-scheduling",
        home.into(),
        None::<crate::types::WorkspaceEntry>,
        String::new(),
        Arc::new(StubProvider::new("unused")),
        "summary-scheduling".into(),
        context_config(),
    )?;
    isolate_test_user_home(&runtime);
    Ok(runtime)
}

#[tokio::test]
async fn summary_prepares_invalidated_instructions_after_initial_resources() -> Result<()> {
    let home = tempdir()?;
    let runtime = runtime(home.path())?;
    drop(runtime.agent_summary().await?);
    runtime
        .inner
        .resources
        .registry
        .invalidate(crate::runtime::resource_observation::ResourceInvalidation::KnownWrite)?;
    drop(runtime.agent_summary().await?);
    let root = runtime.inner.mutation_owner.capture()?.unwrap();
    runtime.capture_instruction_resources(&root, &runtime.inner.config_snapshot.load_full())?;
    runtime.join_owned_mutations().await
}

#[test]
fn summary_trigger_projection_filters_active_triggers_without_token_fields() -> Result<()> {
    let active: ExternalTriggerRecord = serde_json::from_value(serde_json::json!({
        "external_trigger_id": "trigger 汉🦀 \"{}[],:\\ ",
        "target_agent_id": "summary-triggers",
        "delivery_mode": "wake_hint",
        "token": "not a summary field",
        "token_hash": "not a summary field either",
        "status": "active",
        "created_at": "2026-10-21T12:00:00Z",
        "delivery_count": 3
    }))?;
    let mut revoked = active.clone();
    revoked.status = ExternalTriggerStatus::Revoked;
    let source = active.clone();
    let id = source.external_trigger_id.as_ptr();
    let target = source.target_agent_id.as_ptr();
    let sources = vec![revoked, source];
    let summaries = active_trigger_summaries(&sources)?;
    assert_eq!(summaries.len(), 1);
    assert_eq!(sources[1].external_trigger_id.as_ptr(), id);
    assert_eq!(sources[1].target_agent_id.as_ptr(), target);
    assert_ne!(summaries[0].external_trigger_id.as_ptr(), id);
    assert_ne!(summaries[0].target_agent_id.as_ptr(), target);
    assert_eq!(
        summaries[0].external_trigger_id,
        sources[1].external_trigger_id
    );
    assert_eq!(summaries[0].target_agent_id, sources[1].target_agent_id);
    let wire = serde_json::to_value(&summaries[0])?;
    assert_eq!(wire["delivery_count"], 3);
    assert!(wire.get("token").is_none());
    assert!(wire.get("token_hash").is_none());
    Ok(())
}

#[tokio::test]
async fn summary_trigger_projection_uses_original_scheduler_read_after_revoke_ack() -> Result<()> {
    let home = tempdir()?;
    let runtime = runtime(home.path())?;
    let trigger = runtime
        .default_external_trigger(CallbackDeliveryMode::WakeHint)
        .await?;
    let original = runtime.capture_scheduler_projection().await?;
    let original_revision = original.scheduling.revision;
    runtime
        .revoke_external_trigger(&trigger.external_trigger_id)
        .await?;
    let current = runtime.capture_scheduler_projection().await?;
    assert!(current.scheduling.revision > original_revision);
    let (old, old_material) = runtime.summary_triggers_from_capture(original.scheduling)?;
    let (new, new_material) = runtime.summary_triggers_from_capture(current.scheduling)?;
    assert_eq!(old.len(), 1);
    assert_eq!(old[0].external_trigger_id, trigger.external_trigger_id);
    assert_eq!(old[0].status, ExternalTriggerStatus::Active);
    assert!(new.is_empty());
    assert_eq!(serde_json::to_value(&old)?[0]["status"], "active");
    drop((old, new, old_material, new_material));
    Ok(())
}

#[tokio::test]
async fn summary_and_get_agent_wire_hold_original_material_without_scheduling_body_sql(
) -> Result<()> {
    let home = tempdir()?;
    let runtime = runtime(home.path())?;
    let trigger = runtime
        .default_external_trigger(CallbackDeliveryMode::WakeHint)
        .await?;
    runtime.await_initial_resources().await;
    let _refresh = runtime.hold_resource_refresh_for_test().await?;
    let mut prepare = runtime.begin_mutation().await?;
    prepare.prepare_current_scheduler_query(None).await?;
    drop(prepare);
    drop(runtime.agent_summary().await?);
    runtime.runtime_db().transaction(|tx| {
        tx.execute_batch("ALTER TABLE external_triggers RENAME TO summary_triggers_forbidden; ALTER TABLE timers RENAME TO summary_timers_forbidden; ALTER TABLE timer_wakes RENAME TO summary_wakes_forbidden")?;
        Ok(())
    })?;
    let summary = runtime.agent_summary().await?;
    let original_dto = serde_json::to_value(&*summary)?;
    let wire = serde_json::to_value(&summary)?;
    assert_eq!(wire, original_dto);
    assert_eq!(
        wire["active_external_triggers"][0]["external_trigger_id"],
        trigger.external_trigger_id
    );
    drop((summary, wire, original_dto));
    let wire = crate::tool::tools::get_agent::execute(&runtime, &serde_json::json!({})).await?;
    assert!(wire.envelope.result.as_ref().unwrap()["agent"].is_object());
    runtime.runtime_db().transaction(|tx| {
        tx.execute_batch("ALTER TABLE summary_wakes_forbidden RENAME TO timer_wakes; ALTER TABLE summary_timers_forbidden RENAME TO timers; ALTER TABLE summary_triggers_forbidden RENAME TO external_triggers")?;
        Ok(())
    })?;
    runtime
        .revoke_external_trigger(&trigger.external_trigger_id)
        .await?;
    Ok(())
}

#[tokio::test]
async fn summary_projection_projects_selected_scheduling_records() -> Result<()> {
    let home = tempdir()?;
    let runtime = runtime(home.path())?;
    runtime
        .default_external_trigger(CallbackDeliveryMode::WakeHint)
        .await?;
    drop(runtime.agent_summary().await?);
    let scheduling = {
        let read = runtime.capture_scheduler_projection().await?;
        read.scheduling
    };
    let projected = project_selected_scheduling_records(scheduling, 0)?;
    drop(projected);
    Ok(())
}
