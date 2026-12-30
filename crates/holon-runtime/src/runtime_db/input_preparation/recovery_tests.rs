use super::recovery_fixture::{legacy_completed_work_fixture, RECOVERY_ID, SOURCE_ID, WORK_ID};
use super::*;
use crate::runtime::{
    resident_input_evidence::{InputEvidenceKey, InputEvidenceReadError},
    resident_task::TaskCaptureRequest,
    resident_work::{WorkCaptureRequest, WorkFamily, WorkKey},
};
use anyhow::Context;
use std::collections::BTreeSet;

fn scope() -> InputEvidenceScope {
    InputEvidenceScope {
        agent_id: "default".into(),
        identity_incarnation: 1,
    }
}

fn request() -> InputEvidenceLoadRequest {
    InputEvidenceLoadRequest {
        query: None,
        windows: Vec::new(),
        mandatory_roots: BTreeSet::new(),
        selected_completion_brief_ids: BTreeSet::new(),
        interrupted_sources: BTreeSet::new(),
        record_limit: 65_536,
        byte_limit: 32 * 1024 * 1024,
    }
}

#[test]
fn original_input_recovery_does_not_promote_historical_work_sources() -> Result<()> {
    let (_directory, db) = legacy_completed_work_fixture(128)?;
    let ledger = InputEvidenceBudgetLedger::new(Default::default())?;
    db.transaction(|tx| {
        let state = AgentState::new("default");
        let key = WorkKey::new(WorkFamily::Work, WORK_ID);
        for with_queries in [false, true] {
            for receipt_only in [false, true] {
                let mut works = WorkCaptureRequest::current();
                if receipt_only {
                    works.nonopen_limit = 0;
                    works.mandatory_roots.insert(key.clone());
                }
                let inputs = request();
                let tasks = TaskCaptureRequest::current();
                let prepared = if with_queries {
                    prepare_original_input_recovery_with_queries_tx(
                        tx,
                        &scope(),
                        &state,
                        &inputs,
                        16,
                        &ledger,
                        &works,
                        &tasks,
                        None,
                    )
                } else {
                    prepare_original_input_recovery_with_work_tx(
                        tx,
                        &scope(),
                        &state,
                        &inputs,
                        16,
                        &ledger,
                        &works,
                        &tasks,
                    )
                }
                .with_context(|| {
                    format!("with_queries={with_queries}, receipt_only={receipt_only}")
                })?;
                let work = prepared.work.as_ref().unwrap().capture(&works)?;
                assert!(
                    work.lookup(&key)?.is_some(),
                    "receipt/display Work body must survive"
                );
                assert_eq!(work.nonopen.keys.len(), if receipt_only { 0 } else { 128 });
                assert!(prepared.scheduler_observer.belongs_to(&scope()));
                let crate::runtime_db::input_evidence_snapshot::InputEvidenceBootstrapSnapshot::Current(
                    snap,
                ) = crate::runtime_db::input_evidence_snapshot::prepare_original_input_recovery_snapshot_tx(
                    tx, &scope(), &inputs,
                )?
                else {
                    anyhow::bail!("recovery scope retired");
                };
                let inputs = snap.resident.capture()?;
                assert!(inputs
                    .lookup(&InputEvidenceKey::new(Family::Message, RECOVERY_ID))
                    .is_err());
                assert!(!inputs.execution.sources.contains_key(SOURCE_ID));
            }
        }
        Ok(())
    })
}

#[test]
fn original_input_recovery_keeps_requested_provider_sources_strict() -> Result<()> {
    let (_directory, db) = legacy_completed_work_fixture(1)?;
    // Keep the body and its Turn assignment, but remove the source's
    // ownership. Explicit recovery must not adopt this unowned source.
    db.transaction(|tx| {
        assert_eq!(
            tx.execute(
                "UPDATE messages SET identity_incarnation=NULL,input_evidence_revision=NULL,
                     input_evidence_birth_seq=NULL WHERE agent_id=?1 AND evidence_id=?2",
                rusqlite::params![scope().agent_id, SOURCE_ID],
            )?,
            1
        );
        Ok(())
    })?;
    let ledger = InputEvidenceBudgetLedger::new(Default::default())?;
    db.transaction(|tx| {
        let state = AgentState::new("default");
        let mut inputs = request();
        inputs
            .mandatory_roots
            .insert(InputEvidenceKey::new(Family::Message, RECOVERY_ID));
        let works = WorkCaptureRequest::current();
        let tasks = TaskCaptureRequest::current();
        for with_queries in [false, true] {
            let prepared = if with_queries {
                prepare_original_input_recovery_with_queries_tx(
                    tx,
                    &scope(),
                    &state,
                    &inputs,
                    16,
                    &ledger,
                    &works,
                    &tasks,
                    None,
                )
            } else {
                prepare_original_input_recovery_with_work_tx(
                    tx,
                    &scope(),
                    &state,
                    &inputs,
                    16,
                    &ledger,
                    &works,
                    &tasks,
                )
            }?;
            assert!(prepared.scheduler_observer.belongs_to(&scope()));
            let crate::runtime_db::input_evidence_snapshot::InputEvidenceBootstrapSnapshot::Current(
                snap,
            ) = crate::runtime_db::input_evidence_snapshot::prepare_original_input_recovery_snapshot_tx(
                tx, &scope(), &inputs,
            )?
            else {
                anyhow::bail!("recovery scope retired");
            };
            let captured = snap.resident.capture()?;
            let recovery = captured
                .lookup(&InputEvidenceKey::new(Family::Message, RECOVERY_ID))?
                .context("explicitly requested recovery Message")?;
            let crate::runtime::resident_input_evidence::PreparedInputEvidence::Message(recovery) =
                &recovery.record
            else {
                anyhow::bail!("unexpected recovery evidence family");
            };
            assert!(captured
                .reject_proven_missing_recovery_source(recovery)
                .is_err());
            assert!(matches!(
                captured.lookup(&InputEvidenceKey::new(Family::Message, SOURCE_ID)),
                Err(InputEvidenceReadError::NeedsPreparation(key))
                if key == InputEvidenceKey::new(Family::Message, SOURCE_ID)
            ));
        }
        Ok(())
    })
}
