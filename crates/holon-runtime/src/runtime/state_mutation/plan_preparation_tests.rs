use super::*;
use crate::runtime_db::{
    input_mutation_receipts::OriginalInputMutationAttempt,
    transitions::{PreparedInputTransition, WorkItemMutation, WorkItemTransitionCommand},
};

#[tokio::test]
async fn original_plan_witness_unknown_fresh_dnc_releases_writer_not_historical_material(
) -> Result<()> {
    {
        let home = tempfile::tempdir()?;
        let runtime = RuntimeHandle::new(
            "default",
            home.path().to_owned(),
            None::<crate::types::WorkspaceEntry>,
            String::new(),
            Arc::new(crate::provider::StubProvider::new("unused")),
            "default".into(),
            crate::runtime::tests::support::context_config(),
        )?;
        runtime.await_initial_resources().await;
        let mut record =
            WorkItemRecord::new("default", "original plan witness", WorkItemState::Open);
        let (_, preparation) = runtime
            .prepare_work_plan_file(&mut record, Some("REAL_PLAN_BODY"))
            .await?;
        let weak_prep = Arc::downgrade(&preparation);
        let mut mutation = runtime.begin_mutation().await?;
        let scope = mutation.input_evidence_scope();
        let mut wrong_scope = scope.clone();
        wrong_scope.identity_incarnation += 1;
        assert!(preparation.validate_scope(&wrong_scope).is_err());
        mutation.attach_plan_preparation(preparation.clone())?;
        let facts = Arc::new(mutation.facts(Default::default()));
        let historical = facts.clone();
        let nonce = crate::ids::audit_event_id();
        let prepared = PreparedInputTransition::work(
            scope.clone(),
            nonce.clone(),
            Utc::now(),
            WorkItemTransitionCommand {
                agent_id: "default".into(),
                mutation: WorkItemMutation::Insert { record },
                agent_state: None,
                brief_evidence: vec![],
                audit_events: vec![],
                index_changes: vec![],
                notify_scheduler: false,
                fault: None,
            },
            Default::default(),
            false,
        )?;
        let witness = super::super::mutation_witness::MutationWitness::input_mutation(
            nonce.clone(),
            OriginalInputMutationAttempt::new(prepared.descriptor().clone()),
        )?
        .with_input_runtime(vec![facts])?;
        let saved = witness.clone();
        let error = mutation
            .commit_transition_inner(nonce, Some(witness), || {
                anyhow::bail!("controlled lost original SQL result")
            })
            .await
            .unwrap_err();
        assert!(error.to_string().contains("controlled lost"));
        assert!(saved.original_attempt_finished());
        assert!(runtime.inner.resources.gate.ready().is_err());
        runtime
            .reconcile_reserved_mutations(&mut mutation.reservations)
            .await?;
        assert!(runtime.inner.resources.gate.ready().is_ok());
        drop((saved, historical, preparation, mutation));
        assert!(weak_prep.upgrade().is_none());
        runtime.join_owned_mutations().await?;
    }
    Ok(())
}

#[tokio::test]
async fn original_work_ack_and_dnc_release_writer_while_facts_clones_hold_material() -> Result<()> {
    for fault in [None, Some(TransitionFaultPoint::BeforeCommit)] {
        let home = tempfile::tempdir()?;
        let runtime = RuntimeHandle::new(
            "default",
            home.path().to_owned(),
            None::<crate::types::WorkspaceEntry>,
            String::new(),
            Arc::new(crate::provider::StubProvider::new("unused")),
            "default".into(),
            crate::runtime::tests::support::context_config(),
        )?;
        runtime.await_initial_resources().await;
        let mut record =
            WorkItemRecord::new("default", "real original Work ACK", WorkItemState::Open);
        let (_, preparation) = runtime
            .prepare_work_plan_file(&mut record, Some("REAL_ORIGINAL_BODY"))
            .await?;
        let weak_prep = Arc::downgrade(&preparation);
        let mut mutation = runtime.begin_mutation().await?;
        mutation.attach_plan_preparation(preparation.clone())?;
        let historical = Arc::new(mutation.facts(Default::default()));
        let historical_clone = historical.clone();
        let result = mutation
            .commit_work_transition(
                crate::ids::audit_event_id(),
                WorkItemTransitionCommand {
                    agent_id: "default".into(),
                    mutation: WorkItemMutation::Insert { record },
                    agent_state: None,
                    brief_evidence: vec![],
                    audit_events: vec![],
                    index_changes: vec![],
                    notify_scheduler: false,
                    fault,
                },
                Default::default(),
                false,
            )
            .await;
        assert_eq!(result.is_err(), fault.is_some());
        assert!(runtime.inner.resources.gate.ready().is_ok());
        assert!(weak_prep.upgrade().is_some());
        drop((mutation, preparation, historical));
        assert!(weak_prep.upgrade().is_some());
        runtime.join_owned_mutations().await?;
        drop((runtime, historical_clone));
        assert!(weak_prep.upgrade().is_none());
    }
    Ok(())
}
