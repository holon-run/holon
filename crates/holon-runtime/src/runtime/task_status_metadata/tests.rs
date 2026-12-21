use super::*;
#[test]
fn completed_capsule_retains_exact_body_and_nonce_on_sql_validation_error() -> Result<()> {
    let home = tempfile::tempdir()?;
    let db = crate::runtime_db::RuntimeDb::open_and_migrate(
        home.path().join("runtime.sqlite"),
        home.path().join("runtime.lock"),
    )?;
    let ledger = InputEvidenceBudgetLedger::new(Default::default())?;
    let scope = super::super::resident_input_evidence::InputEvidenceScope {
        agent_id: "original-capsule".into(),
        identity_incarnation: 1,
    };
    let evidence = serde_json::json!({"detail":{"worktree":{"cleanup_error":"x".repeat(65*1024)}}});
    let key = ControlKey {
        agent_id: scope.agent_id.clone(),
        identity_incarnation: 1,
        command_id: "accepted-original".into(),
    };
    let target = ControlCancellationTarget {
        obligation_id: "original-artifact".into(),
        target_kind: crate::runtime_db::control_transition::ControlCancellationKind::Worktree,
        target_identity: "original-task".into(),
        target_generation: serde_json::json!({"owner_epoch":1}),
        target: serde_json::json!({}),
    };
    let mut capsule = OriginalControlMetadataCapsule::completed(
        scope.clone(),
        &key,
        &target,
        evidence,
        chrono::Utc::now(),
    );
    let request = TaskDomainLoadRequest {
        recovery_at: None,
        query: Default::default(),
        capture: super::super::resident_task::TaskCaptureRequest::current(),
        byte_limit: 4096,
        record_limit: 65536,
    };
    let prepared = capsule.prepare(None, None)?;
    let descriptor = prepared.descriptor().clone();
    let work = crate::runtime_db::work_snapshot::WorkDomainLoadRequest {
        capture: super::super::resident_work::WorkCaptureRequest::current(),
        record_limit: 65536,
        byte_limit: 4096,
    };
    let _error = db
        .transitions_in_scope(&scope)
        .commit_prepared_transition_with_work_request_and_memory_budget(
            prepared, &work, &ledger, &request,
        )
        .err()
        .context("SQL phase should reject completed material")?;
    assert_eq!(capsule.prepare(None, None)?.descriptor(), &descriptor);
    assert!(capsule.pending_evidence.is_none() && capsule.frozen.is_some());
    assert!(
        serde_json::to_value(capsule.frozen.as_deref().unwrap())?["evidence"]["detail"]["worktree"]
            ["cleanup_error"]
            .as_str()
            .unwrap()
            .len()
            == 65 * 1024
    );
    Ok(())
}
