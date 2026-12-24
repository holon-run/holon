use super::*;
use crate::runtime::tests::support::{context_config, StubProvider};

fn fixture() -> (tempfile::TempDir, tempfile::TempDir, RuntimeHandle) {
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        home.path().to_path_buf(),
        workspace.path().to_path_buf(),
        String::new(),
        Arc::new(StubProvider::new("unused")),
        "default".into(),
        context_config(),
    )
    .unwrap();
    runtime
        .runtime_db()
        .agent_identities()
        .upsert(&crate::types::AgentIdentityRecord::new(
            "default",
            crate::types::AgentKind::Default,
            crate::types::AgentVisibility::Public,
            crate::types::AgentOwnership::SelfOwned,
            crate::types::AgentProfilePreset::PublicNamed,
            None,
            None,
        ))
        .unwrap();
    (home, workspace, runtime)
}

#[tokio::test]
async fn brief_known_publication_fault_restores_exact_event_once() {
    let (_home, _workspace, runtime) = fixture();
    runtime
        .storage()
        .enable_event_bus(crate::storage::EventBus::new(16))
        .unwrap();
    let mut receiver = runtime.storage().subscribe_events().unwrap().unwrap();
    let brief = BriefRecord::new("default", BriefKind::Ack, "exact Brief ACK", None, None);
    runtime.inject_next_transition_fault(TransitionFaultPoint::BeforeCacheUpdate);
    runtime.persist_brief(&brief).await.unwrap();

    let actual = runtime
        .storage()
        .read_brief_by_id(&brief.id)
        .unwrap()
        .unwrap();
    let events = runtime.storage().read_recent_events(32).unwrap();
    let created = events
        .iter()
        .filter(|event| event.kind == "brief_created")
        .collect::<Vec<_>>();
    assert_eq!(created.len(), 1);
    assert_eq!(actual.created_event_seq, Some(created[0].event_seq));
    assert_eq!(
        runtime.agent_state().await.unwrap().last_brief_at,
        Some(actual.created_at)
    );
    assert!(runtime.inner.mutation_owner.capture().is_ok());
    let mut published = Vec::new();
    while let Ok(event) = receiver.try_recv() {
        if event.event.kind == "brief_created" {
            published.push(event.event);
        }
    }
    assert_eq!(published, vec![(*created[0]).clone()]);

    runtime.persist_brief(&brief).await.unwrap();
    assert_eq!(
        runtime.storage().read_brief_by_id(&brief.id).unwrap(),
        Some(actual)
    );
    assert_eq!(
        runtime
            .storage()
            .read_recent_events(32)
            .unwrap()
            .iter()
            .filter(|event| event.kind == "brief_created")
            .count(),
        1
    );
    while let Ok(event) = receiver.try_recv() {
        assert_ne!(
            event.event.kind, "brief_created",
            "replay cannot republish its audit event"
        );
    }
}

#[tokio::test]
async fn accepted_brief_worker_survives_cancelled_api_caller() {
    let (_home, _workspace, runtime) = fixture();
    let reservation = runtime.inner.mutation_owner.reserve().await.unwrap();
    let brief = BriefRecord::new("default", BriefKind::Ack, "owned publication", None, None);
    let caller_runtime = runtime.clone();
    let caller_brief = brief.clone();
    let caller = tokio::spawn(async move { caller_runtime.persist_brief(&caller_brief).await });
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            if !runtime.inner.mutation_tasks.lock().unwrap().all_finished() {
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
    runtime.join_owned_mutations().await.unwrap();

    let actual = runtime
        .storage()
        .read_brief_by_id(&brief.id)
        .unwrap()
        .unwrap();
    assert!(actual.created_event_seq.is_some());
    assert_eq!(
        runtime.agent_state().await.unwrap().last_brief_at,
        Some(actual.created_at)
    );
    assert_eq!(
        runtime
            .storage()
            .read_recent_events(32)
            .unwrap()
            .iter()
            .filter(|event| event.kind == "brief_created")
            .count(),
        1
    );
    assert!(runtime.inner.mutation_owner.capture().is_ok());
}
