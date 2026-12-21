use super::*;
use crate::{
    runtime::resident_task::{TaskCaptureRequest, TaskFamily, TaskKey},
    runtime_db::task_snapshot::{
        prepare_task_write_tx, register_task_writes_tx, TaskDomainLoadRequest,
    },
};
use std::collections::BTreeSet;
fn qualified(
    host: &RuntimeHost,
    id: &str,
) -> Result<(AgentIdentityRecord, AgentDeletionJob, TaskRecord)> {
    let identity = crate::deletion::tests::metadata_identity(host, id);
    let task = TaskRecord {
        id: format!("task:{id}"),
        agent_id: id.into(),
        kind: TaskKind::CommandTask,
        status: TaskStatus::Running,
        created_at: Utc::now() - chrono::Duration::seconds(2),
        updated_at: Utc::now() - chrono::Duration::seconds(1),
        parent_message_id: None,
        work_item_id: None,
        summary: Some("original task".into()),
        detail: None,
        recovery: None,
    };
    let scope = InputEvidenceScope {
        agent_id: id.into(),
        identity_incarnation: identity.incarnation,
    };
    host.runtime_db().transaction(|tx| {
        let keys = BTreeSet::from([TaskKey::new(TaskFamily::Task, &task.id)]);
        let proof = prepare_task_write_tx(tx, &scope, &keys)?;
        crate::runtime_db::repositories::upsert_task_tx(tx, &task)?;
        let state = crate::runtime_db::context_inputs::ContextDurableRead::new(tx, id)
            .scope_facts()?
            .state
            .unwrap();
        register_task_writes_tx(
            tx,
            &proof,
            &keys,
            &state,
            &TaskDomainLoadRequest {
                recovery_at: None,
                query: Default::default(),
                capture: TaskCaptureRequest::current(),
                record_limit: 4096,
                byte_limit: 4 * 1024 * 1024,
            },
        )?;
        Ok(())
    })?;
    let (_, mut job, _) =
        host.runtime_db()
            .agent_deletions()
            .begin(id, identity.revision, "fixture", false)?;
    job.phase = AgentDeletionPhase::Quiesce;
    job.status = AgentDeletionStatus::Running;
    host.runtime_db().agent_deletions().update(&job)?;
    Ok((identity, job, task))
}
#[tokio::test]
async fn deletion_task_known_publication_fault_retains_sparse_ack_without_replaying_body(
) -> Result<()> {
    let (_home, host) = crate::deletion::tests::metadata_test_host();
    let (identity, job, task) = qualified(&host, "task-delete-known")?;
    let owner = host
        .bridge()
        .mutation_owner_for(&identity.agent_id, identity.incarnation)?;
    let state = Arc::new(
        host.runtime_db()
            .agent_states()
            .latest(&identity.agent_id)?
            .unwrap(),
    );
    let episodes = Arc::new(crate::runtime::resident_state::ResidentEpisodes::bootstrap(
        &identity.agent_id,
        identity.incarnation,
        12,
        true,
        Vec::new(),
    )?);
    let mut reservation = owner.reserve().await?;
    reservation.begin(crate::ids::audit_event_id())?;
    reservation.committed_prepared(state.clone(), Some(episodes), None)?;
    reservation.publish(state)?;
    drop(reservation);
    host.fail_next_external_mutation_publication();
    assert_eq!(
        host.terminalize_deletion_tasks(&identity.agent_id, &job, Utc::now())
            .await?,
        1
    );
    let root = owner
        .capture()?
        .context("cold metadata publication missing")?;
    assert!(root.tasks.is_none() && root.episodes.is_none());
    assert_eq!(
        host.runtime_db().tasks().latest(&task.id)?.unwrap().status,
        TaskStatus::Cancelled
    );
    let before: u64 = host.runtime_db().connection()?.query_row(
        "SELECT revision FROM task_domain_current WHERE agent_id=?1",
        [&identity.agent_id],
        |r| r.get(0),
    )?;
    assert_eq!(
        host.terminalize_deletion_tasks(&identity.agent_id, &job, Utc::now())
            .await?,
        0
    );
    assert_eq!(
        host.runtime_db().connection()?.query_row(
            "SELECT revision FROM task_domain_current WHERE agent_id=?1",
            [&identity.agent_id],
            |r| r.get::<_, u64>(0)
        )?,
        before
    );
    assert!(owner.try_reserve().is_ok());
    host.shutdown().await?;
    Ok(())
}
#[tokio::test]
async fn deletion_task_lost_ack_keeps_original_unknown_and_never_replays_cleanup() -> Result<()> {
    let (_home, host) = crate::deletion::tests::metadata_test_host();
    let (identity, job, task) = qualified(&host, "task-delete-unknown")?;
    let scope = InputEvidenceScope {
        agent_id: identity.agent_id.clone(),
        identity_incarnation: identity.incarnation,
    };
    let ledger = host.bridge().input_evidence_budget()?;
    let original = job.clone();
    let task_id = task.id.clone();
    let result: Result<()> = host
        .commit_deletion_identity_metadata(
            identity.agent_id.clone(),
            Some(identity.incarnation),
            vec![],
            move |host| {
                let _ack = host.runtime_db().cancel_task_for_deletion(
                    &scope,
                    &original,
                    &task_id,
                    Utc::now(),
                    &ledger,
                )?;
                Err(crate::runtime_db::persistence::mark_persistence_failure(
                    anyhow!("original deletion Task ACK lost"),
                    crate::runtime_db::PersistenceCertainty::Indeterminate,
                    crate::runtime_db::persistence::PersistenceFailurePhase::Commit,
                    None,
                ))
            },
        )
        .await;
    assert!(result
        .unwrap_err()
        .downcast_ref::<DeletionMetadataPending>()
        .is_some());
    let owner = host
        .bridge()
        .mutation_owner_for(&identity.agent_id, identity.incarnation)?;
    assert!(matches!(
        owner.capture(),
        Err(crate::runtime::mutation_owner::MutationOwnerError::NeedsReconcile(_))
    ));
    assert_eq!(
        host.runtime_db().tasks().latest(&task.id)?.unwrap().status,
        TaskStatus::Cancelled
    );
    // A retry is not allowed to turn a subsequent no-op into absence proof.
    assert!(host
        .commit_deletion_identity_metadata(
            identity.agent_id.clone(),
            Some(identity.incarnation),
            vec![],
            move |_| -> Result<((), AgentIdentityRecord)> {
                panic!("unknown original phase must prevent all new SQL")
            }
        )
        .await
        .is_err());
    assert!(matches!(
        owner.capture(),
        Err(crate::runtime::mutation_owner::MutationOwnerError::NeedsReconcile(_))
    ));
    host.shutdown().await?;
    Ok(())
}
