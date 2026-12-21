use super::*;
use crate::types::{AgentState, BriefKind, BriefRecord};

fn cold_host() -> (tempfile::TempDir, RuntimeHost, String) {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(
        home.path().join("config.json"),
        r#"{"model":{"default":"openai/gpt-5.4"}}"#,
    )
    .unwrap();
    let mut config = AppConfig::load_with_home(Some(home.path().to_path_buf())).unwrap();
    config.user_home_dir = Some(home.path().to_path_buf());
    let host = RuntimeHost::new_with_provider(
        config,
        Arc::new(crate::provider::StubProvider::new("unused")),
    )
    .unwrap();
    let identity = host.ensure_default_agent_identity().unwrap();
    host.runtime_db()
        .agent_states()
        .upsert_for_fixture(&AgentState::new(&identity.agent_id))
        .unwrap();
    (home, host, identity.agent_id)
}

#[tokio::test]
async fn cold_brief_known_publication_fault_replays_only_original_notifications() {
    let (_home, host, agent_id) = cold_host();
    let identity = host.agent_identity_record(&agent_id).unwrap().unwrap();
    let owner = host
        .inner
        .mutation_owners
        .current_owner(&agent_id, identity.incarnation)
        .unwrap();
    let mut receiver = host.subscribe_events();
    let brief = BriefRecord::new(&agent_id, BriefKind::Ack, "cold exact ACK", None, None);
    host.fail_next_external_mutation_publication();
    let error = host
        .persist_cold_brief_evidence(brief.clone())
        .await
        .unwrap_err();
    assert!(error
        .to_string()
        .contains("committed but publication requires reconciliation"));
    assert!(owner.capture().is_err());
    assert!(receiver.try_recv().is_err());
    let actual = host
        .agent_storage(&agent_id)
        .unwrap()
        .read_brief_by_id(&brief.id)
        .unwrap()
        .unwrap();
    assert!(actual.created_event_seq.is_some());

    let reservations = host
        .reserve_agent_mutations(&[agent_id.clone()])
        .await
        .unwrap();
    drop(reservations);
    assert!(owner.capture().is_ok());
    let published = receiver.try_recv().unwrap();
    assert_eq!(published.event.kind, "brief_created");
    assert_eq!(Some(published.event.event_seq), actual.created_event_seq);
    assert!(receiver.try_recv().is_err());
    assert_eq!(
        host.agent_storage(&agent_id)
            .unwrap()
            .read_recent_events(32)
            .unwrap()
            .iter()
            .filter(|event| event.kind == "brief_created")
            .count(),
        1
    );
    assert!(
        host.inner.runtimes.read().await.agents.is_empty(),
        "a cold notice does not activate its agent"
    );
    host.persist_cold_brief_evidence(brief).await.unwrap();
    assert!(
        receiver.try_recv().is_err(),
        "an observed original replay cannot publish again"
    );
    assert_eq!(
        host.runtime_db()
            .connection()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM input_mutation_receipts", [], |row| {
                row.get::<_, i64>(0)
            },)
            .unwrap(),
        1
    );
    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn external_result_known_ack_preserves_work_until_original_publication_recovers() {
    use crate::runtime::resident_work::WorkCaptureRequest;
    let (_home, host, agent_id) = cold_host();
    let runtime = Box::pin(host.default_runtime()).await.unwrap();
    let work =
        Box::pin(runtime.create_work_item("external Result owner".into(), None, None, Vec::new()))
            .await
            .unwrap();
    let identity = host.agent_identity_record(&agent_id).unwrap().unwrap();
    let owner = host
        .inner
        .mutation_owners
        .current_owner(&agent_id, identity.incarnation)
        .unwrap();
    let before = owner.capture().unwrap().unwrap();
    let mut brief = BriefRecord::new(
        &agent_id,
        BriefKind::Result,
        "external actual result",
        None,
        None,
    );
    brief.work_item_id = Some(work.id.clone());
    // Keep the actual reserved group until its Known facts are inspected;
    // the loaded run loop may otherwise reconcile immediately after return.
    let mut reservations = Box::pin(host.reserve_agent_mutations(&[agent_id.clone()]))
        .await
        .unwrap();
    let event = crate::types::brief_created_event_for(&brief).unwrap();
    let scope = InputEvidenceScope {
        agent_id: agent_id.clone(),
        identity_incarnation: identity.incarnation,
    };
    let command = PreparedExternalInputEvidence::brief_created(
        runtime
            .storage()
            .prepare_input_evidence(
                scope,
                event.id.clone(),
                brief.created_at,
                InputEvidenceWrite::BriefCreated {
                    brief: brief.clone(),
                    event,
                },
            )
            .unwrap(),
    )
    .unwrap();
    host.fail_next_external_mutation_publication();
    let publication_error =
        Box::pin(host.commit_external_input_evidence(&mut reservations, command))
            .await
            .unwrap_err();
    assert!(
        owner.capture().is_err(),
        "external Result error before Known publication: {publication_error:#}"
    );
    {
        let recovery = reservations[0].recovery().unwrap().unwrap();
        let KnownCommit::State {
            work: Some(known), ..
        } = recovery.known.unwrap()
        else {
            panic!("known external Result ACK omitted Work");
        };
        let captured = known.capture(&WorkCaptureRequest::current()).unwrap();
        assert_eq!(
            captured.latest_results[&work.id].as_ref().unwrap().brief_id,
            brief.id
        );
    }
    Box::pin(host.reconcile_external_mutations(&mut reservations))
        .await
        .unwrap();
    drop(reservations);
    let after = owner.capture().unwrap().unwrap();
    let captured = after
        .work
        .as_ref()
        .unwrap()
        .capture(&WorkCaptureRequest::current())
        .unwrap();
    assert_eq!(
        captured.latest_results[&work.id].as_ref().unwrap().brief_id,
        brief.id
    );
    assert!(before
        .work
        .as_ref()
        .unwrap()
        .capture(&WorkCaptureRequest::current())
        .unwrap()
        .latest_results[&work.id]
        .is_none());
    Box::pin(host.persist_cold_brief_evidence(brief))
        .await
        .unwrap();
    assert_eq!(
        runtime.storage().latest_work_item(&work.id).unwrap(),
        Some(work)
    );
    Box::pin(host.shutdown()).await.unwrap();
}

#[tokio::test]
async fn cancelled_cold_brief_caller_leaves_owned_publication_to_host_shutdown() {
    let (_home, host, agent_id) = cold_host();
    let identity = host.agent_identity_record(&agent_id).unwrap().unwrap();
    let owner = host
        .inner
        .mutation_owners
        .current_owner(&agent_id, identity.incarnation)
        .unwrap();
    let reservation = owner.reserve().await.unwrap();
    let brief = BriefRecord::new(&agent_id, BriefKind::Ack, "cold owned ACK", None, None);
    let caller_host = host.clone();
    let caller_brief = brief.clone();
    let caller =
        tokio::spawn(async move { caller_host.persist_cold_brief_evidence(caller_brief).await });
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if !host
                .inner
                .external_mutation_tasks
                .lock()
                .unwrap()
                .is_empty()
            {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    caller.abort();
    assert!(caller.await.unwrap_err().is_cancelled());
    drop(reservation);
    host.shutdown().await.unwrap();
    let actual = host
        .agent_storage(&agent_id)
        .unwrap()
        .read_brief_by_id(&brief.id)
        .unwrap()
        .unwrap();
    assert!(actual.created_event_seq.is_some());
    assert_eq!(
        host.agent_storage(&agent_id)
            .unwrap()
            .read_recent_events(32)
            .unwrap()
            .iter()
            .filter(|event| event.kind == "brief_created")
            .count(),
        1
    );
    assert!(owner.capture().is_ok());
}

#[tokio::test]
async fn retention_known_publication_fault_preserves_the_complete_scope_group() {
    let (_home, host, first) = cold_host();
    let second_identity = AgentIdentityRecord::new(
        "retention-peer",
        AgentKind::Named,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    host.runtime_db()
        .agent_identities()
        .upsert(&second_identity)
        .unwrap();
    host.runtime_db()
        .agent_states()
        .upsert_for_fixture(&AgentState::new(&second_identity.agent_id))
        .unwrap();
    let scopes = [&first, &second_identity.agent_id]
        .into_iter()
        .map(|agent_id| InputEvidenceScope {
            agent_id: agent_id.clone(),
            identity_incarnation: 1,
        })
        .collect::<Vec<_>>();
    let owners = scopes
        .iter()
        .map(|scope| {
            host.inner
                .mutation_owners
                .current_owner(&scope.agent_id, scope.identity_incarnation)
                .unwrap()
        })
        .collect::<Vec<_>>();
    let now = Utc::now();
    let mut old_ids = Vec::new();
    let mut live_ids = Vec::new();
    for scope in &scopes {
        for old in [true, false] {
            let mut entry = TranscriptEntry::new(
                &scope.agent_id,
                crate::types::TranscriptEntryKind::IncomingMessage,
                None,
                None,
                json!({}),
            );
            entry.created_at = if old {
                now - chrono::Duration::days(100)
            } else {
                now
            };
            host.runtime_db()
                .transcript_entries()
                .append_in_scope(scope, &entry)
                .unwrap();
            if old {
                old_ids.push(entry.id);
            } else {
                live_ids.push(entry.id);
            }
        }
    }
    let policy = RuntimeDbRetentionPolicy {
        enabled: true,
        transcript_entries_min_rows: 1,
        tool_executions_min_rows: 1,
        ..Default::default()
    };
    host.fail_next_external_mutation_publication();
    let error = host
        .run_scoped_retention_pass(policy, now)
        .await
        .unwrap_err();
    assert!(error
        .to_string()
        .contains("committed but publication requires reconciliation"));
    assert!(owners.iter().all(|owner| owner.capture().is_err()));
    for id in &old_ids {
        assert!(host
            .runtime_db()
            .transcript_entries()
            .by_id(None, id)
            .unwrap()
            .is_none());
    }
    for id in &live_ids {
        assert!(host
            .runtime_db()
            .transcript_entries()
            .by_id(None, id)
            .unwrap()
            .is_some());
    }
    let reservations = host
        .reserve_mutation_scopes(
            &scopes
                .iter()
                .map(|scope| (scope.agent_id.clone(), scope.identity_incarnation))
                .collect::<Vec<_>>(),
        )
        .await
        .unwrap();
    assert!(owners.iter().all(|owner| owner.capture().is_ok()));
    for (scope, old_id) in scopes.iter().zip(&old_ids) {
        let unavailable: bool = host.runtime_db().connection().unwrap().query_row(
            "SELECT EXISTS(SELECT 1 FROM input_evidence_prune_tombstones WHERE agent_id=?1 AND identity_incarnation=?2 AND family='transcript' AND record_id=?3)",
            rusqlite::params![scope.agent_id, scope.identity_incarnation, old_id], |row| row.get(0)).unwrap();
        assert!(unavailable);
    }
    drop(reservations);
    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn retention_empty_inventory_protects_deleting_evidence_and_preserves_unknown_gate() {
    let (_home, host, agent_id) = cold_host();
    let mut identity = host.agent_identity_record(&agent_id).unwrap().unwrap();
    let scope = InputEvidenceScope {
        agent_id: agent_id.clone(),
        identity_incarnation: identity.incarnation,
    };
    let now = Utc::now();
    let mut old_id = String::new();
    for old in [true, false] {
        let mut entry = TranscriptEntry::new(
            &agent_id,
            crate::types::TranscriptEntryKind::IncomingMessage,
            None,
            None,
            json!({}),
        );
        entry.created_at = if old {
            now - chrono::Duration::days(100)
        } else {
            now
        };
        host.runtime_db()
            .transcript_entries()
            .append_in_scope(&scope, &entry)
            .unwrap();
        if old {
            old_id = entry.id;
        }
    }
    let owner = host
        .bridge()
        .mutation_owner_for(&agent_id, identity.incarnation)
        .unwrap();
    // Model a deletion transaction that changed durable identity but lost its
    // ACK. Retention must neither guess that outcome nor touch its gate.
    let key = {
        let mut reservation = owner.reserve().await.unwrap();
        let key = reservation
            .begin("retention-original-unknown".into())
            .unwrap();
        identity.status = AgentRegistryStatus::Deleting;
        identity.updated_at += chrono::Duration::milliseconds(1);
        host.runtime_db()
            .agent_identities()
            .upsert(&identity)
            .unwrap();
        key
    };
    let policy = RuntimeDbRetentionPolicy {
        enabled: true,
        transcript_entries_min_rows: 1,
        tool_executions_min_rows: 1,
        ..Default::default()
    };
    assert!(host
        .runtime_db()
        .retention_input_scopes(policy.clone(), now)
        .unwrap()
        .is_empty());
    let report = tokio::time::timeout(
        Duration::from_secs(5),
        host.run_scoped_retention_pass(policy, now),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(report.transcript_entries.deleted_rows, 0);
    assert_eq!(
        report
            .transcript_entries
            .protection_reasons
            .get("identity_deleting"),
        Some(&1)
    );
    assert!(host
        .runtime_db()
        .transcript_entries()
        .by_id(None, &old_id)
        .unwrap()
        .is_some());
    let revision: u64 = host.runtime_db().connection().unwrap().query_row(
        "SELECT input_evidence_revision FROM transcript_entries WHERE agent_id=?1 AND identity_incarnation=?2 AND evidence_id=?3",
        rusqlite::params![agent_id, identity.incarnation, old_id], |row| row.get(0),
    ).unwrap();
    assert!(revision > 0);
    assert!(
        matches!(owner.capture(), Err(MutationOwnerError::NeedsReconcile(pending)) if pending == key)
    );
    {
        let reservation = owner.reserve().await.unwrap();
        let recovery = reservation.recovery().unwrap().unwrap();
        assert_eq!(recovery.key, key);
        assert!(recovery.known.is_none());
        assert!(recovery.witness.is_none());
    }
    host.shutdown().await.unwrap();
    assert!(
        matches!(owner.capture(), Err(MutationOwnerError::NeedsReconcile(pending)) if pending == key)
    );
}

#[tokio::test]
async fn external_prepared_group_mismatch_is_rejected_before_sql() {
    let (_home, host, agent_id) = cold_host();
    let identity = host.agent_identity_record(&agent_id).unwrap().unwrap();
    let owner = host
        .inner
        .mutation_owners
        .current_owner(&agent_id, identity.incarnation)
        .unwrap();
    let mut reservations = host
        .reserve_agent_mutations(&[agent_id.clone()])
        .await
        .unwrap();
    let brief = BriefRecord::new(
        &agent_id,
        BriefKind::Ack,
        "wrong original group",
        None,
        None,
    );
    let event = crate::types::brief_created_event_for(&brief).unwrap();
    let storage = host.agent_storage(&agent_id).unwrap();
    let mut receiver = host.subscribe_events();
    let command = PreparedExternalInputEvidence::brief_created(
        storage
            .prepare_input_evidence(
                InputEvidenceScope {
                    agent_id: agent_id.clone(),
                    identity_incarnation: identity.incarnation + 1,
                },
                event.id.clone(),
                chrono::Utc::now(),
                InputEvidenceWrite::BriefCreated { brief, event },
            )
            .unwrap(),
    )
    .unwrap();
    let error = host
        .commit_external_input_evidence(&mut reservations, command)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("complete reserved group"));
    assert!(owner.capture().is_ok());
    assert!(receiver.try_recv().is_err());
    assert_eq!(
        host.runtime_db()
            .connection()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM input_mutation_receipts", [], |row| {
                row.get::<_, i64>(0)
            })
            .unwrap(),
        0
    );
    drop(reservations);
    host.shutdown().await.unwrap();
}
