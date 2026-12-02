use super::*;
#[path = "complete_api_tests.rs"]
mod complete_api;
use crate::{
    provider::StubProvider,
    runtime::resident_input_evidence::InputEvidenceScope,
    types::{AgentOwnership, AgentProfilePreset},
};

fn host() -> Result<(tempfile::TempDir, RuntimeHost)> {
    let home = tempfile::tempdir()?;
    std::fs::write(
        home.path().join("config.json"),
        r#"{"model":{"default":"openai/gpt-5.4"}}"#,
    )?;
    let mut config = AppConfig::load_with_home(Some(home.path().to_path_buf()))?;
    config.user_home_dir = Some(home.path().to_path_buf());
    let host = RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("done")))?;
    host.ensure_default_agent_identity()?;
    Ok((home, host))
}

#[tokio::test]
async fn loaded_state_rename_ack_and_recovery_need_no_observer_preparation() -> Result<()> {
    for outcome in ["normal", "known_install_failure", "lost_ack"] {
        let (_home, host) = host()?;
        let id = "loaded-state-rename";
        host.create_named_agent(id, None).await?;
        let runtime = host.get_public_agent(id).await?;
        runtime.await_initial_resources_for_test().await;
        let _refresh = runtime.hold_resource_refresh_for_test().await?;
        if outcome == "lost_ack" {
            let before = Arc::new(host.agent_identity_record(id)?.unwrap());
            let operation = ids::audit_event_id();
            let mut reservations = host.reserve_agent_mutations(&[id.into()]).await?;
            reservations[0].begin_identity_rename(operation.clone(), before.clone())?;
            // Keep the real receipt but lose the original ACK before recording it.
            drop(
                host.runtime_db()
                    .agent_identities()
                    .rename(&before, outcome, "test", &operation)?,
            );
            drop(reservations);
        } else {
            if outcome == "known_install_failure" {
                host.fail_next_external_mutation_publication();
            }
            let result = host.rename_public_agent(id, outcome, "test").await;
            assert_eq!(result.is_err(), outcome == "known_install_failure");
        }
        // A writer/recovery boundary, never the following State read, publishes.
        drop(host.reserve_agent_mutations(&[id.into()]).await?);
        let db = host.runtime_db();
        let reads = db.reader_pool_stats_for_tests().checkout_attempts;
        let preparations = db.preparation_pool_stats_for_tests().checkout_attempts;
        let writer = db.reader_pool_writer_weak_for_tests().upgrade().unwrap();
        let writes = writer.write_channel_admissions_for_tests()?;
        let projection = runtime.operator_state_read_projection(10, 10).await?;
        assert_eq!(projection.agent.identity.name.as_deref(), Some(outcome));
        assert_eq!(db.reader_pool_stats_for_tests().checkout_attempts, reads);
        assert_eq!(
            db.preparation_pool_stats_for_tests().checkout_attempts,
            preparations
        );
        assert_eq!(writer.write_channel_admissions_for_tests()?, writes);
        drop(projection);
        drop(_refresh);
        host.shutdown().await?;
    }
    Ok(())
}

#[tokio::test]
async fn full_fleet_summary_refuses_unproved_no_state_without_partial_return_or_activation(
) -> Result<()> {
    let (_home, host) = host()?;
    let identity = register(&host, "z-unproved-no-state", "summary-parent")?;
    let summaries = host.list_agents().await?;
    assert!(summaries
        .iter()
        .any(|summary| summary.agent.id == identity.agent_id));
    drop(summaries);
    assert!(host.inner.runtimes.read().await.agents.is_empty());
    assert_eq!(host.inner.input_evidence_budget.report()?.observed_bytes, 0);
    // A normal new identity has explicit fresh-empty continuity. Remove only
    // that proof to model an unprepared legacy namespace, not a fresh Agent.
    assert_eq!(
        host.runtime_db().connection()?.execute(
            "DELETE FROM agent_episode_continuity WHERE agent_id=?1 AND identity_incarnation=?2",
            rusqlite::params![identity.agent_id, identity.incarnation],
        )?,
        1
    );
    let error = host.list_agents().await.unwrap_err();
    assert!(
        matches!(
            error.downcast_ref::<rusqlite::Error>(),
            Some(rusqlite::Error::QueryReturnedNoRows)
        ),
        "{error:#}"
    );
    assert!(host.inner.runtimes.read().await.agents.is_empty());
    assert!(host
        .runtime_db()
        .agent_states()
        .latest(&identity.agent_id)?
        .is_none());
    assert_eq!(host.inner.input_evidence_budget.report()?.observed_bytes, 0);
    host.shutdown().await?;
    Ok(())
}

fn register(host: &RuntimeHost, id: &str, parent: &str) -> Result<AgentIdentityRecord> {
    let record = AgentIdentityRecord::new(
        id,
        AgentKind::Named,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    )
    .with_lineage_parent_agent_id(Some(parent.into()));
    host.append_agent_identity(&record)?;
    host.runtime_db().agent_identities().upsert(&record)?;
    Ok(record)
}

#[tokio::test]
async fn fleet_list_observes_committing_members_without_database_admission() -> Result<()> {
    let (_home, host) = host()?;
    // The complete committed roster remains observable during a later mutation.
    let pending = register(&host, "z-pending", "isolation-parent")?;
    register(&host, "a-healthy", "isolation-parent")?;
    host.refresh_agent_list()?;
    let mut reservations = host
        .reserve_agent_mutations(&[pending.agent_id.clone()])
        .await?;
    reservations[0].begin(ids::audit_event_id())?;

    let db = host.runtime_db();
    let writer = db.reader_pool_writer_weak_for_tests().upgrade().unwrap();
    let reads = db.reader_pool_stats_for_tests().checkout_attempts;
    let preparations = db.preparation_pool_stats_for_tests().checkout_attempts;
    let writes = writer.write_channel_admissions_for_tests()?;
    let entries = tokio::time::timeout(
        Duration::from_millis(250),
        host.list_agent_entries_for_parent(Some("isolation-parent")),
    )
    .await??;
    assert_eq!(
        entries
            .iter()
            .map(|entry| entry.identity.agent_id.as_str())
            .collect::<Vec<_>>(),
        ["a-healthy", "z-pending"]
    );
    let observed = entries[1].observation.expect("versioned observation");
    assert_eq!(
        observed.status,
        crate::types::AgentListObservationStatus::Committing
    );
    let owner = host
        .inner
        .mutation_owners
        .current_owner(&pending.agent_id, pending.incarnation)?;
    assert!(matches!(
        owner.capture(),
        Err(MutationOwnerError::NeedsReconcile(_))
    ));
    drop(entries);
    assert_eq!(db.reader_pool_stats_for_tests().checkout_attempts, reads);
    assert_eq!(
        db.preparation_pool_stats_for_tests().checkout_attempts,
        preparations
    );
    assert_eq!(writer.write_channel_admissions_for_tests()?, writes);
    assert!(host.inner.runtimes.read().await.agents.is_empty());

    reservations[0].definitely_not_committed()?;
    drop(reservations);
    let entries = host
        .list_agent_entries_for_parent(Some("isolation-parent"))
        .await?;
    assert_eq!(
        entries
            .iter()
            .map(|entry| entry.identity.agent_id.as_str())
            .collect::<Vec<_>>(),
        ["a-healthy", "z-pending"]
    );
    drop(entries);
    assert_eq!(host.inner.input_evidence_budget.report()?.observed_bytes, 0);
    host.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn fleet_list_keeps_last_committed_observation_until_publication() -> Result<()> {
    use crate::runtime::mutation_owner::{IdentityMutationFacts, KnownCommit};
    use crate::types::AgentListObservationStatus;

    let (_home, host) = host()?;
    let identity = register(&host, "committed-roster", "committed-parent")?;
    let mut state = AgentState::new(&identity.agent_id);
    state.status = AgentStatus::AwakeIdle;
    let db = host.runtime_db();
    db.agent_states()
        .initialize_cold_for_fixture(&state, identity.incarnation)?;
    host.refresh_agent_list()?;
    let before = host
        .list_agent_entries_for_parent(Some("committed-parent"))
        .await?;
    let version = before[0].observation.unwrap();
    assert_eq!(before[0].status, AgentStatus::AwakeIdle);
    drop(before);

    let mut reservations = host
        .reserve_agent_mutations(&[identity.agent_id.clone()])
        .await?;
    reservations[0].begin(ids::audit_event_id())?;
    state.status = AgentStatus::Stopped;
    db.transaction(|tx| {
        crate::runtime_db::evidence::upsert_agent_state_tx(tx, &state)?;
        Ok(())
    })?;
    MutationReservation::committed_all(
        &mut reservations,
        vec![KnownCommit::Metadata(Arc::new(IdentityMutationFacts {
            identity: Some(Arc::new(identity.clone())),
            state: Some(Arc::new(state)),
        }))],
    )?;
    let owner = host
        .inner
        .mutation_owners
        .current_owner(&identity.agent_id, identity.incarnation)?;
    let reads = db.reader_pool_stats_for_tests().checkout_attempts;
    let writer = db.reader_pool_writer_weak_for_tests().upgrade().unwrap();
    let writes = writer.write_channel_admissions_for_tests()?;
    for _ in 0..3 {
        let during = host
            .list_agent_entries_for_parent(Some("committed-parent"))
            .await?;
        assert_eq!(during[0].status, AgentStatus::AwakeIdle);
        let observation = during[0].observation.unwrap();
        assert_eq!(observation.owner_epoch, version.owner_epoch);
        assert_eq!(
            observation.publication_generation,
            version.publication_generation
        );
        assert_eq!(observation.status, AgentListObservationStatus::Committing);
        assert!(matches!(
            owner.capture(),
            Err(MutationOwnerError::NeedsReconcile(_))
        ));
    }
    assert_eq!(db.reader_pool_stats_for_tests().checkout_attempts, reads);
    assert_eq!(writer.write_channel_admissions_for_tests()?, writes);

    // Cancellation transfers the known ACK; observation never repairs it.
    drop(reservations);
    let during = host
        .list_agent_entries_for_parent(Some("committed-parent"))
        .await?;
    assert_eq!(during[0].status, AgentStatus::AwakeIdle);
    assert_eq!(
        during[0].observation.unwrap().status,
        AgentListObservationStatus::ReconciliationPending
    );
    drop(during);
    let reservations = host
        .reserve_agent_mutations(&[identity.agent_id.clone()])
        .await?;
    drop(reservations);
    let after = host
        .list_agent_entries_for_parent(Some("committed-parent"))
        .await?;
    assert_eq!(after[0].status, AgentStatus::Stopped);
    let current = after[0].observation.unwrap();
    assert!(current.publication_generation > version.publication_generation);
    assert_eq!(current.status, AgentListObservationStatus::Current);
    drop(after);
    host.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn fleet_list_keeps_identity_change_fenced_even_with_previous_observation() -> Result<()> {
    let (_home, host) = host()?;
    let identity = register(&host, "identity-change-roster", "identity-parent")?;
    host.refresh_agent_list()?;
    let before = host.list_agent_entries().await?;
    assert!(before
        .iter()
        .any(|entry| entry.identity.agent_id == identity.agent_id));
    drop(before);
    let mut reservations = host
        .reserve_agent_mutations(&[identity.agent_id.clone()])
        .await?;
    MutationReservation::begin_all_identity_change(&mut reservations, ids::audit_event_id())?;
    let error = host.list_agent_entries().await.unwrap_err();
    assert_unavailable(&error, AgentListUnavailable::ReconciliationPending);
    MutationReservation::definitely_not_committed_all(&mut reservations)?;
    drop(reservations);
    host.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn fleet_list_refuses_missing_unlisted_and_changed_publications() -> Result<()> {
    let (_home, host) = host()?;
    // Model inventory discovery before its initial projection is prepared.
    let unavailable = AgentIdentityRecord::new(
        "a-unavailable",
        AgentKind::Named,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    )
    .with_lineage_parent_agent_id(Some("isolation-parent".into()));
    host.inner.registry.append_agent_identity(&unavailable)?;
    host.runtime_db().agent_identities().upsert(&unavailable)?;
    register(&host, "z-healthy", "isolation-parent")?;
    let error = host.list_agent_entries().await.unwrap_err();
    assert_unavailable(&error, AgentListUnavailable::Missing);
    host.refresh_agent_list()?;
    // The canonical identity changes before its replacement projection is ready.
    let mut changed = unavailable.clone();
    changed.revision += 1;
    host.inner.registry.append_agent_identity(&changed)?;
    let error = host.list_agent_entries().await.unwrap_err();
    assert_unavailable(&error, AgentListUnavailable::RevisionChanged);

    host.inner
        .mutation_owners
        .forget_agent_list(&changed.agent_id, changed.incarnation);
    let error = host
        .list_agent_entries_for_parent(Some("isolation-parent"))
        .await
        .unwrap_err();
    assert_unavailable(&error, AgentListUnavailable::Unlisted);
    let healthy = host.agent_identity_record("z-healthy")?.unwrap();
    host.inner
        .mutation_owners
        .forget_agent_list(&healthy.agent_id, healthy.incarnation);
    let error = host
        .list_agent_entries_for_parent(Some("isolation-parent"))
        .await
        .unwrap_err();
    assert_unavailable(&error, AgentListUnavailable::Unlisted);
    assert!(host
        .list_agent_entries_for_parent(Some("other-parent"))
        .await?
        .is_empty());
    assert_eq!(host.inner.input_evidence_budget.report()?.observed_bytes, 0);
    host.shutdown().await?;
    Ok(())
}

fn assert_unavailable(error: &anyhow::Error, reason: AgentListUnavailable) {
    assert!(
        error.is::<crate::runtime_db::RuntimeDbRetryableError>(),
        "{error:#}"
    );
    assert_eq!(
        error
            .downcast_ref::<AgentListUnavailable>()
            .unwrap()
            .to_string(),
        reason.to_string(),
        "{error:#}"
    );
}

#[tokio::test]
async fn fleet_list_keeps_request_cancellation_as_a_failure() -> Result<()> {
    let (_home, host) = host()?;
    let identity = host.ensure_default_agent_identity()?;
    host.inner
        .mutation_owners
        .forget_agent_list(&identity.agent_id, identity.incarnation);
    let scope = crate::runtime_db::RuntimeDbReadScope::new(
        std::time::Instant::now() + Duration::from_secs(5),
    );
    scope.cancel();
    let db = host.runtime_db().with_read_scope(scope);
    let error = host
        .list_agent_entries_for_parent_in(None, &db)
        .await
        .unwrap_err();
    assert_eq!(
        error
            .downcast_ref::<crate::runtime_db::RuntimeDbRetryableError>()
            .unwrap()
            .operation(),
        "scoped reader"
    );
    host.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn full_fleet_summaries_filter_before_copy_and_keep_cold_agents_unloaded() -> Result<()> {
    let (_home, host) = host()?;
    for id in ["z-cold-summary", "a-cold-summary"] {
        let identity = register(&host, id, "summary-parent")?;
        let mut state = AgentState::new(id);
        state.last_wake_reason = Some(format!("stored {id} 汉🦀"));
        host.runtime_db()
            .agent_states()
            .initialize_cold_for_fixture(&state, identity.incarnation)?;
    }
    for (id, private) in [("private-summary", true), ("deleting-summary", false)] {
        let mut record = register(&host, id, "summary-parent")?;
        record.name = Some(format!("{id} {}", "excluded 汉🦀".repeat(8192)));
        if private {
            record.visibility = AgentVisibility::Private;
        } else {
            record.status = AgentRegistryStatus::Deleting;
        }
        host.append_agent_identity(&record)?;
        host.runtime_db().agent_identities().upsert(&record)?;
    }
    let summaries = host.list_agents().await?;
    let ids = summaries
        .iter()
        .map(|summary| summary.agent.id.as_str())
        .collect::<Vec<_>>();
    let config = host.config();
    let mut expected = vec![
        "a-cold-summary",
        config.default_agent_id.as_str(),
        "z-cold-summary",
    ];
    expected.sort_unstable();
    assert_eq!(ids, expected);
    for summary in &summaries {
        if summary.agent.id.ends_with("-cold-summary") {
            assert_eq!(
                summary.agent.last_wake_reason.as_deref(),
                Some(format!("stored {} 汉🦀", summary.agent.id).as_str())
            );
        }
    }
    assert!(host.inner.runtimes.read().await.agents.is_empty());
    drop(summaries);
    assert_eq!(host.inner.input_evidence_budget.report()?.observed_bytes, 0);
    host.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn full_fleet_inventory_survives_summary_wire_cache_and_last_slice() -> Result<()> {
    let (_home, host) = host()?;
    let identities = host
        .inner
        .registry
        .agent_identity_reads(&host.inner.input_evidence_budget, |record| {
            record.status == AgentRegistryStatus::Active
        })?;
    let (identity, inventory) = identities.into_iter().next().context("default identity")?;
    let guard = Arc::downgrade(&inventory.guard()?);
    let summary = host
        .local_agent_summary(&identity.agent_id)
        .await
        .map_err(anyhow::Error::from)?
        .with_fleet_inventory(&inventory)?;
    let expected = serde_json::to_value(&summary)?;
    drop(inventory);
    assert!(guard.upgrade().is_some());
    let bytes = summary.into_json_bytes()?;
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&bytes)?,
        expected
    );
    let cache = bytes.clone();
    let slice = bytes.slice(1..bytes.len() - 1);
    drop(bytes);
    assert!(guard.upgrade().is_some());
    drop(cache);
    assert!(guard.upgrade().is_some());
    drop(slice);
    assert!(guard.upgrade().is_none());
    assert!(host.inner.runtimes.read().await.agents.is_empty());
    assert_eq!(host.inner.input_evidence_budget.report()?.observed_bytes, 0);
    host.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn full_fleet_inventory_checks_scope_and_admits_holder_before_growth() -> Result<()> {
    let (_home, host) = host()?;
    let identity = host.ensure_default_agent_identity()?;
    let ledger = &host.inner.input_evidence_budget;
    let scope = InputEvidenceScope {
        agent_id: identity.agent_id.clone(),
        identity_incarnation: identity.incarnation,
    };
    let summary = || async {
        host.local_agent_summary(&identity.agent_id)
            .await
            .map_err(anyhow::Error::from)
    };
    let measure = ResourceReadMaterial::with_test_limits(ledger, &scope, 4 * 1024 * 1024, 8192)?;
    let first = summary().await?.with_fleet_inventory(&measure)?;
    let usage = measure.finish()?;
    drop((first, measure));
    let exact = ResourceReadMaterial::with_test_limits(ledger, &scope, usage.0, usage.1)?;
    drop(summary().await?.with_fleet_inventory(&exact)?);
    assert_eq!(exact.finish()?, usage);
    drop(exact);
    for (bytes, records) in [(usage.0 - 1, usage.1), (usage.0, usage.1 - 1)] {
        let phase = ResourceReadMaterial::with_test_limits(ledger, &scope, bytes, records)?;
        let error = summary().await?.with_fleet_inventory(&phase).unwrap_err();
        assert!(format!("{error:#}").contains("ResourceExhausted"));
        assert!(phase.finish().is_err());
        assert!(phase.read(|| Ok(())).is_err());
    }
    for foreign in [
        InputEvidenceScope {
            agent_id: "other-summary-agent".into(),
            ..scope.clone()
        },
        InputEvidenceScope {
            identity_incarnation: scope.identity_incarnation + 1,
            ..scope.clone()
        },
    ] {
        let phase =
            ResourceReadMaterial::with_test_limits(ledger, &foreign, 4 * 1024 * 1024, 8192)?;
        let before = phase.finish()?;
        let error = summary().await?.with_fleet_inventory(&phase).unwrap_err();
        assert!(format!("{error:#}").contains("inventory scope differs"));
        assert_eq!(phase.finish()?, before);
    }
    assert_eq!(ledger.report()?.observed_bytes, 0);
    host.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn fleet_public_filter_does_not_copy_excluded_inventory_or_activate_cold_agents() -> Result<()>
{
    let (_home, host) = host()?;
    register(&host, "selected-roster", "lineage-parent")?;
    let first = host
        .list_agent_entries_for_parent(Some("lineage-parent"))
        .await?;
    assert_eq!(first.len(), 1);
    let usage = first[0].material.finish()?;
    let expected = serde_json::to_value(&first)?;
    drop(first);
    for (id, parent, private, deleting) in [
        ("private-roster", "lineage-parent", true, false),
        ("unrelated-roster", "other-parent", false, false),
        ("deleting-roster", "lineage-parent", false, true),
    ] {
        let mut record = register(&host, id, parent)?;
        record.name = Some(format!("{id}{}", "unselected 汉🦀".repeat(8192)));
        if private {
            record.visibility = AgentVisibility::Private;
        }
        if deleting {
            record.status = AgentRegistryStatus::Deleting;
        }
        host.append_agent_identity(&record)?;
        host.runtime_db().agent_identities().upsert(&record)?;
    }
    let next = host
        .list_agent_entries_for_parent(Some("lineage-parent"))
        .await?;
    assert_eq!(serde_json::to_value(&next)?, expected);
    assert_eq!(next[0].material.finish()?, usage);
    assert!(host.inner.runtimes.read().await.agents.is_empty());
    drop(next);
    assert_eq!(host.inner.input_evidence_budget.report()?.observed_bytes, 0);
    host.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn fleet_wire_keeps_every_original_acquisition_until_cache_and_slice_release() -> Result<()> {
    let (_home, host) = host()?;
    register(&host, "second-wire-agent", "wire-parent")?;
    let entries = host.list_agent_entries().await?;
    let expected = serde_json::to_value(&entries)?;
    let guards = entries
        .iter()
        .map(|entry| Ok(Arc::downgrade(&entry.material.guard()?)))
        .collect::<Result<Vec<_>>>()?;
    assert_eq!(guards.len(), 2);
    let bytes = entries.into_json_bytes()?;
    let cache = bytes.clone();
    let slice = bytes.slice(1..bytes.len() - 1);
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&bytes)?,
        expected
    );
    drop(bytes);
    assert!(guards.iter().all(|guard| guard.upgrade().is_some()));
    drop(cache);
    assert!(guards.iter().all(|guard| guard.upgrade().is_some()));
    drop(slice);
    assert!(guards.iter().all(|guard| guard.upgrade().is_none()));
    assert_eq!(host.inner.input_evidence_budget.report()?.observed_bytes, 0);
    let empty = host
        .list_agent_entries_for_parent(Some("no-such-parent"))
        .await?;
    assert_eq!(empty.into_json_bytes()?.as_ref(), b"[]");
    assert_eq!(host.inner.input_evidence_budget.report()?.observed_bytes, 0);
    host.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn fleet_wire_exact_cumulative_allowance_and_one_short_latch() -> Result<()> {
    let (_home, host) = host()?;
    let original = host.list_agent_entries().await?;
    let scope = InputEvidenceScope {
        agent_id: original[0].identity.agent_id.clone(),
        identity_incarnation: original[0].identity.incarnation,
    };
    let ledger = &host.inner.input_evidence_budget;
    let product = |phase: &ResourceReadMaterial| -> Result<_> {
        phase
            .read(|| {
                resource_io::admit_cloned_value(&original[0].entry)?;
                let mut entries = Vec::new();
                crate::runtime_db::repositories::reserve_source_vec_slot(&mut entries)?;
                entries.push(OwnedAgentListEntry {
                    entry: original[0].entry.clone(),
                    material: phase.clone(),
                });
                Ok(OwnedAgentListRead { entries })
            })?
            .into_json_bytes()
    };
    let measure = ResourceReadMaterial::with_test_limits(ledger, &scope, 4 * 1024 * 1024, 8192)?;
    let bytes = product(&measure)?;
    let usage = measure.finish()?;
    drop((bytes, measure));
    let exact = ResourceReadMaterial::with_test_limits(ledger, &scope, usage.0, usage.1)?;
    let bytes = product(&exact)?;
    assert_eq!(exact.finish()?, usage);
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&bytes)?,
        serde_json::to_value(&original)?
    );
    drop((bytes, exact));
    for (bytes, records) in [(usage.0 - 1, usage.1), (usage.0, usage.1 - 1)] {
        let phase = ResourceReadMaterial::with_test_limits(ledger, &scope, bytes, records)?;
        let error = product(&phase).unwrap_err();
        assert!(format!("{error:#}").contains("ResourceExhausted"));
        assert!(phase.finish().is_err());
        assert!(phase.read(|| Ok(())).is_err());
    }
    drop(original);
    assert_eq!(ledger.report()?.observed_bytes, 0);
    host.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn cold_roster_updates_at_the_external_rename_ack() -> Result<()> {
    let (_home, host) = host()?;
    let identity = register(&host, "cold-renamed", "rename-parent")?;
    let mut state = AgentState::new(&identity.agent_id);
    state.status = AgentStatus::Asleep;
    host.runtime_db()
        .agent_states()
        .initialize_cold_for_fixture(&state, identity.incarnation)?;
    host.refresh_agent_list()?;
    host.rename_public_agent(&identity.agent_id, "Renamed cold Agent", "operator")
        .await?;

    let reads = host
        .runtime_db()
        .reader_pool_stats_for_tests()
        .checkout_attempts;
    let entries = host
        .list_agent_entries_for_parent(Some("rename-parent"))
        .await?;
    assert_eq!(
        host.runtime_db()
            .reader_pool_stats_for_tests()
            .checkout_attempts,
        reads
    );
    assert_eq!(entries.len(), 1);
    assert_eq!(
        entries[0].identity.name.as_deref(),
        Some("Renamed cold Agent")
    );
    assert_eq!(entries[0].status, AgentStatus::Asleep);
    assert!(host.inner.runtimes.read().await.agents.is_empty());
    host.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn fleet_list_retains_same_identity_observation_during_repair_and_owner_handoff() -> Result<()>
{
    use crate::types::AgentListObservationStatus;

    let (_home, host) = host()?;
    let identity = register(&host, "retained-roster", "retained-parent")?;
    let db = host.runtime_db();
    let mut state = AgentState::new(&identity.agent_id);
    state.status = AgentStatus::Asleep;
    db.agent_states()
        .initialize_cold_for_fixture(&state, identity.incarnation)?;
    host.refresh_agent_list()?;
    let before = host
        .list_agent_entries_for_parent(Some("retained-parent"))
        .await?;
    let version = before[0].observation.unwrap();
    let status = before[0].status.clone();
    drop(before);
    db.transaction(|tx| {
        tx.execute_batch("ALTER TABLE work_items RENAME TO unavailable_list_work")?;
        Ok(())
    })?;
    // Force producer preparation to fail without changing the identity.
    let _ = host.refresh_agent_list();
    let during = host
        .list_agent_entries_for_parent(Some("retained-parent"))
        .await?;
    assert_eq!(during[0].status, status);
    let observation = during[0].observation.unwrap();
    assert_eq!(
        observation.status,
        AgentListObservationStatus::RepairPending
    );
    assert_eq!(observation.owner_epoch, version.owner_epoch);
    assert_eq!(
        observation.publication_generation,
        version.publication_generation
    );
    drop(during);
    db.transaction(|tx| {
        tx.execute_batch("ALTER TABLE unavailable_list_work RENAME TO work_items")?;
        Ok(())
    })?;
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let (_, observation) = host
                .inner
                .mutation_owners
                .agent_list_projection(&identity, None, db)?;
            if observation.status == AgentListObservationStatus::Current {
                break anyhow::Ok(());
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await??;

    let (owner, reservation) = host.inner.mutation_owners.claim_reserved(
        &identity.agent_id,
        identity.incarnation,
        None,
    )?;
    assert!(owner.capture()?.is_none());
    let during = host
        .list_agent_entries_for_parent(Some("retained-parent"))
        .await?;
    assert_eq!(during[0].status, status);
    assert_eq!(
        during[0].observation.unwrap().status,
        AgentListObservationStatus::OwnerPending
    );
    assert!(during[0].observation.unwrap().owner_epoch < owner.owner_epoch());
    drop((during, reservation, owner));
    host.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn cold_roster_repairs_a_failed_publication_without_a_new_mutation() -> Result<()> {
    let (_home, host) = host()?;
    let identity = register(&host, "cold-repair", "repair-parent")?;
    let mut state = AgentState::new(&identity.agent_id);
    state.status = AgentStatus::Asleep;
    let db = host.runtime_db();
    db.agent_states()
        .initialize_cold_for_fixture(&state, identity.incarnation)?;
    host.refresh_agent_list()?;

    // The rename transaction needs State and Audit. Only list preparation
    // needs the open Work inventory of this idle Agent.
    db.transaction(|tx| {
        tx.execute_batch("ALTER TABLE work_items RENAME TO unavailable_list_work")?;
        Ok(())
    })?;
    host.rename_public_agent(&identity.agent_id, "First name", "operator")
        .await?;
    host.rename_public_agent(&identity.agent_id, "Latest name", "operator")
        .await?;
    let latest = host
        .agent_identity_record(&identity.agent_id)?
        .context("renamed identity")?;
    assert_eq!(latest.revision, identity.revision + 2);
    assert!(host
        .inner
        .mutation_owners
        .agent_list_projection(&latest, None, db)
        .unwrap_err()
        .is::<crate::runtime_db::RuntimeDbRetryableError>());

    // A repair obligation must not look like removal from a successful list.
    let error = host.list_agent_entries().await.unwrap_err();
    assert_unavailable(&error, AgentListUnavailable::RepairPending);

    db.transaction(|tx| {
        tx.execute_batch("ALTER TABLE unavailable_list_work RENAME TO work_items")?;
        Ok(())
    })?;
    let writer = db
        .reader_pool_writer_weak_for_tests()
        .upgrade()
        .context("writer")?;
    let writes = writer.write_channel_admissions_for_tests()?;
    tokio::time::timeout(Duration::from_secs(5), async {
        // Inspect the publication before calling the list API.
        loop {
            if host
                .inner
                .mutation_owners
                .agent_list_projection(&latest, None, db)
                .is_ok()
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await?;
    let reads = db.reader_pool_stats_for_tests().checkout_attempts;
    let entries = host
        .list_agent_entries_for_parent(Some("repair-parent"))
        .await?;
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].identity.name.as_deref(), Some("Latest name"));
    assert_eq!(entries[0].status, AgentStatus::Asleep);
    assert_eq!(db.reader_pool_stats_for_tests().checkout_attempts, reads);
    assert_eq!(writer.write_channel_admissions_for_tests()?, writes);
    assert!(host.inner.runtimes.read().await.agents.is_empty());
    host.shutdown().await?;
    Ok(())
}
