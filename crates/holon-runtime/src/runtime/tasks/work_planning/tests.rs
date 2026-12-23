use super::*;
use crate::{
    runtime::resident_input_evidence::InputEvidenceScope,
    runtime_db::{
        evidence::{append_message_tx, upsert_agent_identity_tx, upsert_agent_state_tx},
        input_evidence_snapshot::{register_committed_input_evidence_tx, CanonicalInputEvidence},
        repositories::{committed_turn_record_tx, insert_new_work_item_tx, upsert_turn_record_tx},
        work_snapshot::{
            prepare_work_domain_snapshot_tx, prepare_work_write_tx, register_work_writes_tx,
            WorkDomainLoadRequest,
        },
        RuntimeDb,
    },
    types::{
        AgentIdentityRecord, AgentKind, AgentOwnership, AgentProfilePreset, AgentRegistryStatus,
        AgentVisibility, AuthorityClass, MessageBody, MessageKind, MessageOrigin, Priority,
        TurnOwner, TurnRecord, TurnTriggerSummary, WorkItemExecutionBinding,
    },
};

#[test]
fn completion_cleanup_observation_requires_actual_original_source() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = RuntimeDb::open_and_migrate(
        dir.path().join("runtime.sqlite"),
        dir.path().join("runtime.lock"),
    )?;
    let scope = InputEvidenceScope {
        agent_id: "completion-observation".into(),
        identity_incarnation: 1,
    };
    let mut identity = AgentIdentityRecord::new(
        &scope.agent_id,
        AgentKind::Named,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    let mut target = WorkItemRecord::new(&scope.agent_id, "original target", WorkItemState::Open);
    target.id = "original-target".into();
    let mut unrelated = WorkItemRecord::new(
        &scope.agent_id,
        "another qualified Work",
        WorkItemState::Open,
    );
    unrelated.id = "unrelated-target".into();
    let state = db.transaction(|tx| {
        upsert_agent_identity_tx(tx, &identity)?;
        let state = AgentState::new(&scope.agent_id);
        upsert_agent_state_tx(tx, &state)?;
        let request = WorkDomainLoadRequest {
            capture: WorkCaptureRequest::current(),
            record_limit: 1024,
            byte_limit: 1024 * 1024,
        };
        prepare_work_domain_snapshot_tx(tx, &scope, &request)?.require_current()?;
        let keys = BTreeSet::from([
            WorkKey::new(WorkFamily::Work, &target.id),
            WorkKey::new(WorkFamily::Work, &unrelated.id),
        ]);
        let proof = prepare_work_write_tx(tx, &scope, &keys)?;
        insert_new_work_item_tx(tx, &target)?;
        insert_new_work_item_tx(tx, &unrelated)?;
        register_work_writes_tx(tx, &proof, &keys, &BTreeSet::new(), &state, &request)?;
        let source = MessageEnvelope::new(
            &scope.agent_id,
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: None,
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: "finish original Work".into(),
            },
        );
        let (source, inserted) = append_message_tx(tx, &source)?;
        assert!(inserted && source.message_seq.is_some());
        let mut turn = TurnRecord::new(&scope.agent_id, "actual-original-turn", 1);
        turn.run_id = Some("original-run".into());
        turn.current_work_item_id = Some(target.id.clone());
        turn.owner = Some(TurnOwner::WorkItem {
            work_item_id: target.id.clone(),
        });
        turn.trigger = Some(TurnTriggerSummary::from_message(&source));
        turn.input_message_ids.push(source.id.clone());
        upsert_turn_record_tx(tx, &turn)?;
        let actual_turn = committed_turn_record_tx(tx, &scope.agent_id, &turn.turn_id)?.record;
        let mut state = state;
        state.turn_index = 1;
        state.current_turn_id = Some(turn.turn_id.clone());
        state.current_run_id = turn.run_id.clone();
        state.current_execution_binding = Some(WorkItemExecutionBinding {
            activation_id: None,
            admission_provenance: None,
            source_message_id: source.id.clone(),
            turn_id: turn.turn_id,
            owner: turn.owner,
            work_item_id: Some(target.id.clone()),
            claimed_work_revision: Some(target.revision),
        });
        upsert_agent_state_tx(tx, &state)?;
        register_committed_input_evidence_tx(
            tx,
            &scope,
            &[
                CanonicalInputEvidence::Message(source),
                CanonicalInputEvidence::Turn(actual_turn),
            ],
        )?;
        Ok(state)
    })?;
    identity.status = AgentRegistryStatus::Deleting;
    db.transaction(|tx| {
        upsert_agent_identity_tx(tx, &identity)?;
        validate_completion_read_admission_tx(tx, &scope, &state, &target)?;
        assert!(validate_completion_read_admission_tx(tx, &scope, &state, &unrelated).is_err());
        let mut no_admission = state.clone();
        no_admission.current_execution_binding = None;
        assert!(validate_completion_read_admission_tx(tx, &scope, &no_admission, &target).is_err());
        let mut fresh = target.clone();
        fresh.id = "new-work-after-deleting".into();
        assert!(validate_completion_read_admission_tx(tx, &scope, &state, &fresh).is_err());
        let mut forged = state.clone();
        forged
            .current_execution_binding
            .as_mut()
            .unwrap()
            .work_item_id = Some(unrelated.id.clone());
        assert!(validate_completion_read_admission_tx(tx, &scope, &forged, &unrelated).is_err());
        let mut successor = identity.clone();
        successor.incarnation += 1;
        crate::runtime_db::projection_fixture::clear_private_projection_fixture_tx(
            tx,
            &scope.agent_id,
        )?;
        upsert_agent_identity_tx(tx, &successor)?;
        assert!(validate_completion_read_admission_tx(tx, &scope, &state, &target).is_err());
        Ok(())
    })?;
    Ok(())
}

#[tokio::test]
async fn focus_command_uses_same_root_trigger_without_canonical_trigger_body_read() -> Result<()> {
    let home = tempfile::tempdir()?;
    let runtime = RuntimeHandle::new(
        "default",
        home.path().into(),
        None::<crate::types::WorkspaceEntry>,
        String::new(),
        Arc::new(crate::provider::StubProvider::new("unused")),
        "default".into(),
        crate::runtime::tests::support::context_config(),
    )?;
    let target = runtime
        .create_work_item("original focus".into(), None, None, vec![])
        .await?;
    runtime
        .default_external_trigger(crate::types::CallbackDeliveryMode::WakeHint)
        .await?;
    let token = runtime.inner.mutation_owner.capture()?.unwrap().token;
    runtime.runtime_db().transaction(|tx| {
        tx.execute_batch("ALTER TABLE external_triggers RENAME TO focus_trigger_forbidden; ALTER TABLE timers RENAME TO focus_timers_forbidden; ALTER TABLE timer_wakes RENAME TO focus_wakes_forbidden")?;
        Ok(())
    })?;
    let prepared = runtime
        .prepare_work_command_read(
            &target,
            WorkCommandReadMode::Focus {
                clear_blocker: false,
            },
        )
        .await?;
    assert!(prepared.protocol.is_none());
    assert!(prepared
        .queue
        .as_ref()
        .unwrap()
        .items
        .iter()
        .any(|item| item.work_item.id == target.id));
    assert_eq!(
        runtime.inner.mutation_owner.capture()?.unwrap().token,
        token
    );
    drop(prepared);
    runtime.runtime_db().transaction(|tx| {
        tx.execute_batch("ALTER TABLE focus_wakes_forbidden RENAME TO timer_wakes; ALTER TABLE focus_timers_forbidden RENAME TO timers; ALTER TABLE focus_trigger_forbidden RENAME TO external_triggers")?;
        Ok(())
    })?;
    Ok(())
}
