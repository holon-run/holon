use super::*;
use crate::{
    context::ContextHistoryPreparation,
    runtime::{
        resident_input_evidence::{
            InputEvidenceFamily as Family, InputEvidenceKey as Key, InputWindowSelector,
        },
        tests::support::{context_config, tempdir, StubProvider},
    },
    runtime_db::{
        evidence::append_message_tx,
        input_evidence_snapshot::{
            register_committed_input_evidence_tx, CanonicalInputEvidence, InputEvidenceLoadRequest,
            InputWindowRequest,
        },
        repositories::upsert_turn_record_tx,
    },
    types::TurnOwner,
};

fn fixture() -> (tempfile::TempDir, RuntimeHandle) {
    let home = tempdir().unwrap();
    let mut config = context_config();
    config.recent_messages = 2;
    config.recent_briefs = 1;
    config.recent_episode_candidates = 2;
    let runtime = RuntimeHandle::new(
        "exact-context-preparation",
        home.path().to_path_buf(),
        None::<crate::types::WorkspaceEntry>,
        String::new(),
        Arc::new(StubProvider::new("unused")),
        "exact-context-preparation".into(),
        config,
    )
    .unwrap();
    (home, runtime)
}

#[tokio::test]
async fn scheduling_context_request_rejects_private_candidate_publication() -> Result<()> {
    let (_home, runtime) = fixture();
    let mut mutation = runtime.begin_mutation().await?;
    mutation.state.current_execution_binding = Some(crate::types::WorkItemExecutionBinding {
        source_message_id: "x".repeat(4096),
        turn_id: "turn".into(),
        work_item_id: None,
        activation_id: None,
        admission_provenance: None,
        owner: None,
        claimed_work_revision: None,
    });
    let capture = super::super::resident_scheduling::SchedulingCaptureRequest::current();
    let error = mutation
        .prepare_owner_scheduling_request(&capture)
        .await
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("cannot publish a private candidate"),
        "{error:#}"
    );
    Ok(())
}

#[tokio::test]
async fn frozen_context_request_prepares_expanded_history_and_episode_limit() -> Result<()> {
    let (_home, runtime) = fixture();
    let mut mutation = runtime.begin_mutation().await?;
    let scope = mutation.input_evidence_scope();
    let owner = TurnOwner::Conversation {
        interaction_id: "fallback-owner-window".into(),
    };
    runtime.inner.runtime_db.transaction(|tx| {
        for index in 1..=6 {
            let mut turn = TurnRecord::new(
                &scope.agent_id,
                format!("turn:frozen-context:{index}"),
                index,
            );
            if index <= 3 {
                turn.owner = Some(owner.clone());
            }
            upsert_turn_record_tx(tx, &turn)?;
            register_committed_input_evidence_tx(
                tx,
                &scope,
                &[CanonicalInputEvidence::Turn(turn)],
            )?;
        }
        Ok(())
    })?;
    mutation
        .prepare_owner_inputs(Default::default(), Default::default())
        .await?;
    let before = mutation.state.clone();
    let mut frozen_config = context_config();
    frozen_config.recent_messages = 6;
    frozen_config.recent_briefs = 4;
    frozen_config.recent_episode_candidates = 5;
    let (_, record_limit, byte_limit) = mutation.context_input_evidence_policy()?;
    let mut request = super::super::context_capture::context_input_evidence_request(
        &mutation.state,
        None,
        &frozen_config,
        ContextHistoryPreparation::default(),
        Default::default(),
        record_limit,
        byte_limit,
    )?;
    request.windows.push(InputWindowRequest {
        selector: InputWindowSelector::OwnerTurns {
            owner: owner.clone(),
        },
        limit: 4,
    });
    assert!(
        mutation
            .input_evidence
            .as_ref()
            .unwrap()
            .capture_for_request(&request)
            .is_err(),
        "the default model's smaller window must not certify this frozen request"
    );
    assert!(mutation
        .capture_context(frozen_config.recent_episode_candidates)
        .is_err());

    // A later config publication cannot replace this explicit request. The loaded
    // caller separately retries if its frozen version changes before returning.
    let mut replacement = (*runtime.inner.config_snapshot.load_full()).clone();
    replacement.base_context_config.recent_messages = 1;
    replacement.base_context_config.recent_episode_candidates = 1;
    runtime.inner.config_snapshot.store(Arc::new(replacement));
    mutation
        .prepare_owner_input_request(&request, frozen_config.recent_episode_candidates)
        .await?;
    let captured =
        mutation.capture_context_with_inputs(frozen_config.recent_episode_candidates, &request)?;
    assert_eq!(captured.state.as_ref(), &before);
    assert_eq!(captured.episode_candidate_limit, 5);
    let inputs = captured.input_evidence.as_ref().unwrap();
    assert_eq!(
        inputs.window(&InputWindowSelector::GlobalTurns, 7)?.len(),
        6
    );
    assert_eq!(
        inputs
            .window(&InputWindowSelector::OwnerTurns { owner }, 4)?
            .len(),
        3
    );
    assert_eq!(
        runtime
            .inner
            .runtime_db
            .agent_states()
            .latest(&before.id)?
            .as_ref(),
        Some(&before)
    );
    Ok(())
}

#[tokio::test]
async fn exact_request_keeps_accepted_and_existing_owner_roots_without_mutating_request(
) -> Result<()> {
    let (_home, runtime) = fixture();
    let accepted = runtime
        .enqueue(MessageEnvelope::new(
            "exact-context-preparation",
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: None,
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: "explicitly selected accepted body remains mandatory".into(),
            },
        ))
        .await?;
    let mut mutation = runtime.begin_mutation().await?;
    let scope = mutation.input_evidence_scope();
    let retained = runtime.inner.runtime_db.transaction(|tx| {
        let message = MessageEnvelope::new(
            &scope.agent_id,
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: None,
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: "original owner dependency".into(),
            },
        );
        let (message, _) = append_message_tx(tx, &message)?;
        register_committed_input_evidence_tx(
            tx,
            &scope,
            &[CanonicalInputEvidence::Message(message.clone())],
        )?;
        Ok(message)
    })?;
    let (_, record_limit, byte_limit) = mutation.context_input_evidence_policy()?;
    let mut request = crate::runtime_db::input_evidence_snapshot::InputEvidenceLoadRequest {
        query: None,
        windows: Vec::new(),
        mandatory_roots: [
            Key::new(Family::Message, &accepted.id),
            Key::new(Family::Message, &retained.id),
        ]
        .into(),
        selected_completion_brief_ids: Default::default(),
        interrupted_sources: Default::default(),
        record_limit,
        byte_limit,
    };
    mutation.prepare_owner_input_request(&request, 2).await?;
    request.mandatory_roots.clear();
    request.windows.push(InputWindowRequest {
        selector: InputWindowSelector::GlobalTurns,
        limit: 7,
    });
    mutation.prepare_owner_input_request(&request, 3).await?;
    assert!(
        request.mandatory_roots.is_empty(),
        "the caller's frozen selection is immutable"
    );
    let domain = mutation.input_evidence.as_ref().unwrap();
    let captured = domain.capture()?;
    for message in [&accepted, &retained] {
        let key = Key::new(Family::Message, &message.id);
        assert!(domain.mandatory_roots().contains(&key));
        assert!(captured.lookup(&key)?.is_some());
    }
    assert_eq!(mutation.state.pending, 1);
    assert_eq!(mutation.queue.len(), 1);
    Ok(())
}

#[tokio::test]
async fn ordinary_scheduler_capture_excludes_prepared_context_history() -> Result<()> {
    let (_home, runtime) = fixture();
    let mut mutation = runtime.begin_mutation().await?;
    let scope = mutation.input_evidence_scope();
    runtime.inner.runtime_db.transaction(|tx| {
        for index in 1..=6 {
            let turn = TurnRecord::new(&scope.agent_id, format!("context-only-{index}"), index);
            upsert_turn_record_tx(tx, &turn)?;
            register_committed_input_evidence_tx(
                tx,
                &scope,
                &[CanonicalInputEvidence::Turn(turn)],
            )?;
        }
        Ok(())
    })?;
    let (_, record_limit, byte_limit) = mutation.context_input_evidence_policy()?;
    let mut request = InputEvidenceLoadRequest {
        query: None,
        windows: vec![InputWindowRequest {
            selector: InputWindowSelector::GlobalTurns,
            limit: 6,
        }],
        mandatory_roots: Default::default(),
        interrupted_sources: Default::default(),
        selected_completion_brief_ids: Default::default(),
        record_limit,
        byte_limit,
    };
    super::super::scheduler::include_scheduler_brief_window(&mut request.windows);
    mutation.prepare_owner_input_request(&request, 2).await?;
    let key = Key::new(Family::Turn, "context-only-6");
    assert!(mutation.capture_input_evidence()?.lookup(&key)?.is_some());
    let before = mutation.capture_published_root()?.token;
    let read = mutation.capture_scheduler_read(
        &crate::runtime::resident_work::WorkCaptureRequest::current(),
        runtime.now(),
    )?;
    assert!(
        read.inputs.lookup(&key).is_err(),
        "an unrelated Context turn must not be captured"
    );
    assert_eq!(mutation.capture_published_root()?.token, before);
    assert!(mutation.capture_input_evidence()?.lookup(&key)?.is_some());
    Ok(())
}

#[tokio::test]
async fn same_owner_window_expansion_attributes_coverage_miss_not_owner_change() -> Result<()> {
    fn stage_count(name: &str) -> u64 {
        crate::diagnostics::attribution::snapshot()
            .into_iter()
            .find(|stage| stage.name == name)
            .map(|stage| stage.count)
            .unwrap_or(0)
    }

    let (_home, runtime) = fixture();
    let mut mutation = runtime.begin_mutation().await?;
    let (_, record_limit, byte_limit) = mutation.context_input_evidence_policy()?;
    let mut expanded = InputEvidenceLoadRequest {
        query: None,
        windows: vec![InputWindowRequest {
            selector: InputWindowSelector::GlobalTurns,
            limit: 8,
        }],
        mandatory_roots: Default::default(),
        interrupted_sources: Default::default(),
        selected_completion_brief_ids: Default::default(),
        record_limit,
        byte_limit,
    };
    super::super::scheduler::include_scheduler_brief_window(&mut expanded.windows);

    let coverage_before = stage_count("db.input.prepare.source.coverage_miss");
    mutation.prepare_owner_input_request(&expanded, 2).await?;
    assert!(
        stage_count("db.input.prepare.source.coverage_miss") >= coverage_before + 1,
        "same-owner window expansion must record coverage_miss"
    );

    // Simulating an inherited input_evidence prepared under an older owner_epoch
    // must record owner_change when a new request misses coverage.
    let current_epoch = mutation.reservations[mutation.primary_index].owner_epoch();
    let inherited = Arc::new(
        (**mutation.input_evidence.as_ref().unwrap())
            .clone()
            .with_owner_epoch(current_epoch.saturating_add(99)),
    );
    mutation.input_evidence = Some(inherited);
    expanded.windows[0].limit = 10;
    let owner_before = stage_count("db.input.prepare.source.owner_change");
    mutation.prepare_owner_input_request(&expanded, 2).await?;
    assert!(
        stage_count("db.input.prepare.source.owner_change") >= owner_before + 1,
        "mismatched owner_epoch must record owner_change"
    );
    Ok(())
}
