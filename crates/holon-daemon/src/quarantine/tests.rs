use super::*;

fn entry(i: usize, size: usize) -> QuarantineEntry {
    QuarantineEntry {
        agent_id: format!("agent_{i}_{}", "a".repeat(size)),
        incarnation: 1,
        generation: 3,
        stage: QuarantineStage::StorageConstructor,
        reason: QuarantineReason::ProjectionChanged,
        detail_code: None,
        failed_at: Utc::now(),
    }
}

#[test]
fn summary_v2_roundtrips_detail_and_legacy_v1_stays_readable() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join(FILE_NAME);
    let detailed = QuarantineEntry {
        reason: QuarantineReason::BootstrapStateInconsistent,
        detail_code: Some(QuarantineDetailCode::InputEvidenceReferenceMissing),
        ..entry(0, 10)
    };
    persist_quarantine_boot(
        dir.path(),
        QuarantineBoot::new("startup_v2_detail", Utc::now(), &[entry(1, 10), detailed]),
    )?;
    let report = read_summary(&path).expect("v2 summary must be readable");
    assert_eq!(report.version, 2);
    assert_eq!(report.current.entries.len(), 2);
    assert_eq!(report.current.entries[0].detail_code, None);
    assert_eq!(
        report.current.entries[1].reason,
        QuarantineReason::BootstrapStateInconsistent
    );
    assert_eq!(
        report.current.entries[1].detail_code,
        Some(QuarantineDetailCode::InputEvidenceReferenceMissing)
    );
    assert_eq!(
        serde_json::to_value(QuarantineReason::BootstrapStateInconsistent).unwrap(),
        "bootstrap_state_inconsistent"
    );
    assert_eq!(
        serde_json::to_value(QuarantineDetailCode::InputEvidenceReferenceMissing).unwrap(),
        "input_evidence_reference_missing"
    );
    assert_eq!(
        serde_json::to_value(QuarantineReason::CommittedPublicationRequiresPreparation).unwrap(),
        "committed_publication_requires_preparation"
    );
    assert!(QuarantineReason::CommittedPublicationRequiresPreparation.requires_explicit_retry());
    assert!(!QuarantineReason::DispatchMemoryMissingStart.requires_explicit_retry());

    // A hand-written v1 summary predating `detail_code` stays readable and
    // deserializes the absent detail as `None` (#4976).
    let legacy = serde_json::json!({
        "version": 1,
        "current": {
            "startup_id": "startup_legacy_v1",
            "started_at": Utc::now().to_rfc3339(),
            "entries": [{
                "agent_id": "legacy-agent",
                "incarnation": 1,
                "generation": 1,
                "stage": "storage_constructor",
                "reason": "current_provider_recovery_evidence_unproven",
                "failed_at": Utc::now().to_rfc3339(),
            }],
            "omitted_entries": 0,
        },
        "history": [],
    });
    std::fs::write(&path, serde_json::to_vec(&legacy)?)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    }
    let report = read_summary(&path).expect("legacy v1 summary must be readable");
    assert_eq!(report.version, 1);
    assert_eq!(report.current.entries[0].detail_code, None);

    // Unknown versions fail closed instead of partially parsing; this is
    // also how an older binary rejects a v2 summary it cannot know.
    for version in [0u8, 3] {
        let mut unknown = legacy.clone();
        unknown["version"] = serde_json::json!(version);
        std::fs::write(&path, serde_json::to_vec(&unknown)?)?;
        assert!(matches!(
            read_summary(&path),
            Err(QuarantineReportUnavailable::Invalid)
        ));
    }
    Ok(())
}

#[test]
fn detail_code_counts_against_the_entry_byte_budget() {
    let oversized = QuarantineEntry {
        reason: QuarantineReason::BootstrapStateInconsistent,
        detail_code: Some(QuarantineDetailCode::InputEvidenceReferenceMissing),
        ..entry(2, 320)
    };
    // The fixed detail code rides the same 512-byte entry cap; an entry
    // that overflows the budget with the detail present stays invalid.
    assert!(serde_json::to_vec(&oversized).unwrap().len() > MAX_ENTRY_BYTES);
    assert!(!oversized.valid());
}

#[test]
fn legacy_v1_entry_near_the_cap_survives_revalidation_and_keeps_history() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join(FILE_NAME);

    // Build the v1 entry independently of the current serializer: adding
    // `,"detail_code":null` during revalidation would exceed the cap (#4976).
    let mut entry_value = serde_json::json!({
        "agent_id": "",
        "incarnation": 1,
        "generation": 3,
        "stage": "storage_constructor",
        "reason": "projection_changed",
        "failed_at": "2026-01-01T00:00:00Z",
    });
    let agent_id = "a".repeat(MAX_ENTRY_BYTES - serde_json::to_vec(&entry_value)?.len());
    entry_value["agent_id"] = serde_json::json!(agent_id);
    assert_eq!(serde_json::to_vec(&entry_value)?.len(), MAX_ENTRY_BYTES);

    let legacy = serde_json::json!({
        "version": 1,
        "current": {
            "startup_id": "startup_v1_near_cap",
            "started_at": Utc::now().to_rfc3339(),
            "entries": [entry_value],
            "omitted_entries": 0,
        },
        "history": [],
    });
    std::fs::write(&path, serde_json::to_vec(&legacy)?)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    }
    let report = read_summary(&path).expect("near-cap v1 summary must stay readable");
    assert_eq!(report.version, 1);
    let legacy_entry = &report.current.entries[0];
    assert_eq!(legacy_entry.agent_id, agent_id);
    assert_eq!(legacy_entry.detail_code, None);
    assert!(legacy_entry.valid());
    assert!(serde_json::to_value(legacy_entry)?
        .get("detail_code")
        .is_none());

    // Persisting on top of the legacy file keeps its current boot in
    // history instead of discarding it after a failed revalidation.
    persist_quarantine_boot(
        dir.path(),
        QuarantineBoot::new("startup_after_v1", Utc::now(), std::iter::empty()),
    )?;
    let report = read_summary(&path).unwrap();
    assert_eq!(report.version, 2);
    assert_eq!(report.history.len(), 1);
    assert_eq!(report.history[0].startup_id, "startup_v1_near_cap");
    assert_eq!(report.history[0].entries[0].agent_id, agent_id);
    Ok(())
}

#[test]
fn quarantine_report_replaces_current_and_keeps_bounded_boot_history() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join(FILE_NAME);
    assert!(matches!(
        read_summary(&path),
        Err(QuarantineReportUnavailable::Missing)
    ));
    let entries: Vec<_> = (0..36).map(|i| entry(i, 300)).collect();
    let time = Utc::now();
    for boot in 0..4 {
        persist_quarantine_boot(
            dir.path(),
            QuarantineBoot::new(&format!("startup_{boot}"), time, &entries),
        )?;
    }
    let report = read_summary(&path).unwrap();
    assert_eq!(report.current.entries.len(), 32);
    assert_eq!(report.current.omitted_entries, 4);
    assert_eq!(report.history.len(), 2);
    assert_eq!(report.history[0].startup_id, "startup_2");
    assert_eq!(report.history[1].startup_id, "startup_1");
    assert!(report.history[1].omitted_entries > 4);
    assert!(fs::metadata(&path)?.len() <= MAX_WRITE_BYTES as u64);

    persist_quarantine_boot(
        dir.path(),
        QuarantineBoot::new("startup_3", time, std::iter::empty()),
    )?;
    let report = read_summary(&path).unwrap();
    assert!(report.current.entries.is_empty());
    assert_eq!(report.history[0].startup_id, "startup_2");
    assert_eq!(report.current.started_at, time);
    Ok(())
}

#[test]
fn quarantine_report_rejects_bad_metadata_without_echoing_it() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join(FILE_NAME);
    let mut entries = vec![entry(0, 1000), entry(1, 0)];
    entries[1].agent_id = "not\na\nsafe\nlabel".into();
    persist_quarantine_boot(
        dir.path(),
        QuarantineBoot::new("startup_redaction", Utc::now(), &entries),
    )?;
    let report = read_summary(&path).unwrap();
    assert!(report.current.entries.is_empty());
    assert_eq!(report.current.omitted_entries, 2);
    fs::write(&path, b"invalid report")?;
    assert!(matches!(
        read_summary(&path),
        Err(QuarantineReportUnavailable::Invalid)
    ));
    fs::write(&path, vec![b' '; MAX_READ_BYTES as usize + 1])?;
    assert!(matches!(
        read_summary(&path),
        Err(QuarantineReportUnavailable::Oversized)
    ));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644))?;
        assert!(matches!(
            read_summary(&path),
            Err(QuarantineReportUnavailable::NotPrivateRegularFile)
        ));
    }
    Ok(())
}
