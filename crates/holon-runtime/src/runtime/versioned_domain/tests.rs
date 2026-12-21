use super::*;

fn scope(agent_id: &str, incarnation: u64) -> InputEvidenceScope {
    InputEvidenceScope {
        agent_id: agent_id.into(),
        identity_incarnation: incarnation,
    }
}

#[test]
fn versioned_domain_rejects_invalid_scope_and_validates_delta_headers() -> Result<()> {
    assert!(
        VersionedDomain::<String, String, u64>::new("Test", scope("", 1), 1, BTreeMap::new())
            .is_err()
    );
    assert!(VersionedDomain::<String, String, u64>::new(
        "Test",
        scope("agent-a", 0),
        1,
        BTreeMap::new()
    )
    .is_err());

    let domain = VersionedDomain::<String, String, u64>::new(
        "Test",
        scope("agent-a", 2),
        5,
        BTreeMap::new(),
    )?;
    // Matching scope and monotonic revision succeeds.
    domain.validate_delta_header("Test", &scope("agent-a", 2), 5, 5, 6, 6, |exp, act| {
        anyhow::anyhow!("mismatch {exp} != {act}")
    })?;
    // Base revision mismatch surfaces typed caller error.
    let mismatch = domain
        .validate_delta_header("Test", &scope("agent-a", 2), 5, 4, 6, 6, |exp, act| {
            anyhow::anyhow!("mismatch {exp} != {act}")
        })
        .unwrap_err();
    assert_eq!(mismatch.to_string(), "mismatch 5 != 4");
    // Foreign scope or regressed revision fails closed.
    assert!(domain
        .validate_delta_header("Test", &scope("agent-b", 2), 5, 5, 6, 6, |e, a| {
            anyhow::anyhow!("mismatch {e} != {a}")
        })
        .is_err());
    assert!(domain
        .validate_delta_header("Test", &scope("agent-a", 2), 5, 5, 4, 4, |e, a| {
            anyhow::anyhow!("mismatch {e} != {a}")
        })
        .is_err());
    Ok(())
}

#[test]
fn scope_liveness_and_domain_drift_classify_explicitly() {
    assert!(ScopeLiveness::ActiveOnly.accepts(AgentRegistryStatus::Active));
    assert!(!ScopeLiveness::ActiveOnly.accepts(AgentRegistryStatus::Deleting));
    assert!(ScopeLiveness::ActiveOrDeletingRecovery.accepts(AgentRegistryStatus::Active));
    assert!(ScopeLiveness::ActiveOrDeletingRecovery.accepts(AgentRegistryStatus::Deleting));

    let work_err: anyhow::Error =
        crate::runtime_db::work_snapshot::WorkSnapshotError::RevisionMismatch {
            expected: 1,
            actual: 2,
        }
        .into();
    assert_eq!(
        DomainDrift::from_error(&work_err),
        DomainDrift {
            work: true,
            task: false,
            scheduling: false,
        }
    );
    // Without DefinitelyNotCommitted certainty, domain drift is NOT retryable.
    assert!(!is_retryable_domain_conflict(&work_err, |d| d.work));
    let retryable = holon_storage::persistence::mark_persistence_failure(
        work_err,
        crate::runtime_db::PersistenceCertainty::DefinitelyNotCommitted,
        crate::runtime_db::PersistenceFailurePhase::Callback,
        None,
    );
    assert!(is_retryable_domain_conflict(&retryable, |d| d.work));
    assert!(!is_retryable_domain_conflict(&retryable, |d| d.task));
}
