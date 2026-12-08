use super::*;

fn scope() -> InputEvidenceScope {
    InputEvidenceScope {
        agent_id: "agent-a".into(),
        identity_incarnation: 1,
    }
}

#[test]
fn native_birth_borrows_validated_scope_and_rejects_drift() -> Result<()> {
    use crate::runtime::resident_input_evidence::InputEvidenceFamily;
    use crate::runtime_db::input_evidence_snapshot::native_birth::NativeInputWriteProof;
    let (_home, db) = fixture()?;
    let scope = scope();
    db.transaction(|tx| {
        let read = ContextDurableRead::new(tx, &scope.agent_id).scope_read()?;
        let independent = NativeInputWriteProof::prepare_tx(tx, &scope, |visit| {
            visit(InputEvidenceFamily::Transcript, "native-scope-read")
        })?
        .expect("native source");
        drop(independent);
        let proof =
            NativeInputWriteProof::prepare_with_scope_read_tx(tx, &scope, Some(&read), |visit| {
                visit(InputEvidenceFamily::Transcript, "native-scope-read")
            })?
            .expect("installed native source");
        drop(proof);
        tx.execute(
            "UPDATE agent_states SET control_revision=control_revision+1",
            [],
        )?;
        assert!(NativeInputWriteProof::prepare_with_scope_read_tx(
            tx,
            &scope,
            Some(&read),
            |visit| visit(InputEvidenceFamily::Transcript, "native-scope-drift"),
        )
        .is_err());
        Ok(())
    })?;
    Ok(())
}

#[test]
fn native_birth_accepts_initial_state_absence_without_qualifying_full_context() -> Result<()> {
    use crate::runtime::resident_input_evidence::InputEvidenceFamily;
    use crate::runtime_db::input_evidence_snapshot::native_birth::NativeInputWriteProof;
    let (_home, db) = fixture()?;
    let (_other_home, other) = fixture()?;
    let scope = scope();
    db.transaction(|tx| {
        tx.execute(
            "CREATE TEMP TABLE initial_state AS SELECT * FROM agent_states WHERE agent_id=?1",
            [&scope.agent_id],
        )?;
        tx.execute(
            "DELETE FROM agent_states WHERE agent_id=?1",
            [&scope.agent_id],
        )?;
        let read = ContextDurableRead::new(tx, &scope.agent_id).scope_read()?;
        assert!(read.facts().state.is_none());
        assert!(read.validate(tx, &scope).is_err());
        let proof =
            NativeInputWriteProof::prepare_with_scope_read_tx(tx, &scope, Some(&read), |visit| {
                visit(InputEvidenceFamily::Transcript, "native-first-state")
            })?
            .expect("active identity permits native birth before State");
        drop(proof);
        let foreign = InputEvidenceScope {
            identity_incarnation: scope.identity_incarnation + 1,
            ..scope.clone()
        };
        assert!(read.validate_identity_scope(tx, &foreign).is_err());
        other.transaction(|other_tx| {
            assert!(read.validate_identity_scope(other_tx, &scope).is_err());
            Ok(())
        })?;
        tx.execute_batch("INSERT INTO agent_states SELECT * FROM initial_state")?;
        assert!(NativeInputWriteProof::prepare_with_scope_read_tx(
            tx,
            &scope,
            Some(&read),
            |visit| visit(InputEvidenceFamily::Transcript, "native-first-state-drift"),
        )
        .is_err());
        tx.execute_batch("DROP TABLE initial_state")?;
        Ok(())
    })?;
    Ok(())
}

#[test]
fn context_scope_read_reuses_original_decode_without_more_material() -> Result<()> {
    let (_home, db) = fixture()?;
    let scope = scope();
    db.transaction(|tx| {
        let read = ContextDurableRead::new(tx, &scope.agent_id).scope_read()?;
        let original = read.facts().state.as_ref().unwrap().id.as_ptr();
        for _ in 0..3 {
            read.validate(tx, &scope)?;
            assert_eq!(read.facts().state.as_ref().unwrap().id.as_ptr(), original);
        }
        let facts = read.into_facts(tx, &scope)?;
        assert_eq!(facts.state.as_ref().unwrap().id.as_ptr(), original);
        Ok(())
    })?;
    Ok(())
}

#[test]
fn context_work_and_task_observations_require_one_current_scope_and_both_revisions() -> Result<()> {
    use crate::{
        runtime::{resident_task::TaskCaptureRequest, resident_work::WorkCaptureRequest},
        runtime_db::{
            task_snapshot::{
                prepare_task_domain_snapshot_tx, validate_task_domain_observation_with_scope_tx,
                TaskDomainLoadRequest, TaskSnapshotError,
            },
            work_snapshot::{
                prepare_work_domain_snapshot_tx, validate_work_domain_observation_with_scope_tx,
                WorkDomainLoadRequest, WorkSnapshotError,
            },
        },
    };

    let dir = tempdir()?;
    let db = RuntimeDb::open_and_migrate(
        dir.path().join("runtime.sqlite"),
        dir.path().join("runtime.lock"),
    )?;
    let scope = scope();
    db.transaction(|tx| {
        crate::runtime_db::evidence::upsert_agent_identity_tx(
            tx,
            &AgentIdentityRecord::new(
                &scope.agent_id,
                AgentKind::Named,
                AgentVisibility::Public,
                AgentOwnership::SelfOwned,
                AgentProfilePreset::PublicNamed,
                None,
                None,
            ),
        )?;
        upsert_agent_state_tx(tx, &AgentState::new(&scope.agent_id))?;
        let work_request = WorkDomainLoadRequest {
            capture: WorkCaptureRequest::current(),
            record_limit: 1024,
            byte_limit: 1024 * 1024,
        };
        let task_request = TaskDomainLoadRequest {
            capture: TaskCaptureRequest::current(),
            query: Default::default(),
            recovery_at: None,
            record_limit: 1024,
            byte_limit: 1024 * 1024,
        };
        let work = prepare_work_domain_snapshot_tx(tx, &scope, &work_request)?
            .require_current()?
            .resident
            .capture(&work_request.capture)?;
        let tasks = prepare_task_domain_snapshot_tx(tx, &scope, &task_request)?
            .require_current()?
            .resident
            .capture(&task_request.capture)?;

        let read = ContextDurableRead::new(tx, &scope.agent_id).scope_read()?;
        validate_work_domain_observation_with_scope_tx(tx, &work.scope, work.revision, &read)?;
        validate_task_domain_observation_with_scope_tx(tx, &tasks.scope, tasks.revision, &read)?;

        let error = validate_work_domain_observation_with_scope_tx(
            tx,
            &work.scope,
            work.revision + 1,
            &read,
        )
        .unwrap_err();
        assert!(matches!(
            error.downcast_ref::<WorkSnapshotError>(),
            Some(WorkSnapshotError::RevisionMismatch { .. })
        ));
        let error = validate_task_domain_observation_with_scope_tx(
            tx,
            &tasks.scope,
            tasks.revision + 1,
            &read,
        )
        .unwrap_err();
        assert!(matches!(
            error.downcast_ref::<TaskSnapshotError>(),
            Some(TaskSnapshotError::RevisionMismatch { .. })
        ));

        let foreign_task = InputEvidenceScope {
            identity_incarnation: scope.identity_incarnation + 1,
            ..scope.clone()
        };
        assert_eq!(
            validate_task_domain_observation_with_scope_tx(
                tx,
                &foreign_task,
                tasks.revision,
                &read
            )
            .unwrap_err()
            .to_string(),
            "context scope read belongs to another transaction or scope"
        );

        tx.execute("UPDATE agent_identities SET status='deleting'", [])?;
        assert_eq!(
            validate_work_domain_observation_with_scope_tx(tx, &work.scope, work.revision, &read)
                .unwrap_err()
                .to_string(),
            "context scope changed after its validated read"
        );
        let read = ContextDurableRead::new(tx, &scope.agent_id).scope_read()?;
        assert_eq!(
            validate_work_domain_observation_with_scope_tx(tx, &work.scope, work.revision, &read)
                .unwrap_err()
                .to_string(),
            "context identity normalized/payload projection mismatch"
        );
        Ok(())
    })
}

#[test]
fn context_scope_read_rejects_foreign_transaction_and_incarnation() -> Result<()> {
    let (_home, db) = fixture()?;
    let (_other_home, other) = fixture()?;
    let scope = scope();
    db.transaction(|tx| {
        let read = ContextDurableRead::new(tx, &scope.agent_id).scope_read()?;
        other.transaction(|other_tx| {
            assert_eq!(
                read.validate(other_tx, &scope).unwrap_err().to_string(),
                "context scope read belongs to another transaction or scope"
            );
            Ok(())
        })?;
        let mut foreign = scope.clone();
        foreign.identity_incarnation += 1;
        assert_eq!(
            read.validate(tx, &foreign).unwrap_err().to_string(),
            "context scope read belongs to another transaction or scope"
        );
        Ok(())
    })
}

#[test]
fn context_scope_read_rejects_next_transaction_on_same_connection() -> Result<()> {
    let (_home, db) = fixture()?;
    let connection = db.connection()?;
    let scope = scope();
    let original = connection.unchecked_transaction()?;
    let read = ContextDurableRead::new(&original, &scope.agent_id).scope_read()?;
    original.execute_batch("COMMIT")?;
    let next = connection.unchecked_transaction()?;
    assert_eq!(
        read.validate(&next, &scope).unwrap_err().to_string(),
        "context scope read belongs to another transaction or scope"
    );
    next.rollback()?;
    Ok(())
}

#[test]
fn context_scope_read_rejects_canonical_drift_and_normalized_mismatch() -> Result<()> {
    let scope = scope();
    for sql in [
        "UPDATE agent_states SET control_revision=control_revision+1",
        "UPDATE agent_states SET payload_json='not JSON'",
        "UPDATE agent_identities SET payload_json='not JSON'",
        "UPDATE agent_identities SET status='deleting'",
    ] {
        let (_home, db) = fixture()?;
        db.transaction(|tx| {
            let read = ContextDurableRead::new(tx, &scope.agent_id).scope_read()?;
            tx.execute(sql, [])?;
            assert_eq!(
                read.validate(tx, &scope).unwrap_err().to_string(),
                "context scope changed after its validated read"
            );
            Ok(())
        })?;
    }
    let (_home, db) = fixture()?;
    db.transaction(|tx| {
        tx.execute("UPDATE agent_identities SET status='deleting'", [])?;
        let read = ContextDurableRead::new(tx, &scope.agent_id).scope_read()?;
        assert_eq!(
            read.validate(tx, &scope).unwrap_err().to_string(),
            "context identity normalized/payload projection mismatch"
        );
        Ok(())
    })
}

#[test]
fn canonical_state_decode_reuses_body_and_rejects_drift() -> Result<()> {
    let (_home, db) = fixture()?;
    let scope = scope();
    let proof = db.transaction(|tx| {
        ContextDurableRead::new(tx, &scope.agent_id)
            .scope_read()?
            .decoded_state()
            .ok_or_else(|| anyhow::anyhow!("canonical decode missing"))
    })?;
    let retained = db.transaction(|tx| {
        let read =
            ContextDurableRead::new(tx, &scope.agent_id).scope_read_using_decode(Some(&proof))?;
        read.validate(tx, &scope)?;
        assert!(Arc::ptr_eq(
            read.facts().state.as_ref().unwrap(),
            &proof.state
        ));
        let retained = read.decoded_state().unwrap();
        tx.execute(
            "UPDATE agent_states SET control_revision=control_revision+1",
            [],
        )?;
        assert!(read.validate(tx, &scope).is_err());
        Ok(retained)
    })?;
    drop((proof, retained));
    Ok(())
}

#[test]
fn canonical_state_decode_never_substitutes_for_changed_rows_or_scope() -> Result<()> {
    for sql in [
        "UPDATE agent_states SET control_revision=control_revision+1",
        "UPDATE agent_states SET payload_json=' ' || payload_json",
        "UPDATE agent_states SET payload_json='not JSON'",
        "UPDATE agent_states SET payload_json=json_set(payload_json,'$.id','foreign')",
        "UPDATE agent_identities SET payload_json=json_set(payload_json,'$.incarnation',2)",
    ] {
        let (_home, db) = fixture()?;
        let scope = scope();
        let proof = db.transaction(|tx| {
            Ok(ContextDurableRead::new(tx, &scope.agent_id)
                .scope_read()?
                .decoded_state()
                .unwrap())
        })?;
        db.transaction(|tx| {
            tx.execute(sql, [])?;
            let durable = ContextDurableRead::new(tx, &scope.agent_id);
            let baseline = durable.scope_read();
            let reused = durable.scope_read_using_decode(Some(&proof));
            match (baseline, reused) {
                (Ok(expected), Ok(actual)) => {
                    assert_eq!(actual.facts().state, expected.facts().state, "{sql}");
                    assert_eq!(actual.facts().identity, expected.facts().identity, "{sql}");
                    assert_eq!(
                        actual.facts().control_revision,
                        expected.facts().control_revision
                    );
                    assert!(
                        !Arc::ptr_eq(actual.facts().state.as_ref().unwrap(), &proof.state),
                        "{sql}"
                    );
                }
                (Err(expected), Err(actual)) => {
                    assert_eq!(format!("{actual:#}"), format!("{expected:#}"), "{sql}")
                }
                _ => panic!("canonical decode behavior changed: {sql}"),
            }
            Ok(())
        })?;
    }
    Ok(())
}
