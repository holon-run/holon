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
async fn frozen_context_request_prepares_expanded_episode_limit_and_transaction_cut() -> Result<()>
{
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
    assert!(mutation
        .capture_context(frozen_config.recent_episode_candidates)
        .is_err());

    let mut replacement = (*runtime.inner.config_snapshot.load_full()).clone();
    replacement.base_context_config.recent_messages = 1;
    replacement.base_context_config.recent_episode_candidates = 1;
    runtime.inner.config_snapshot.store(Arc::new(replacement));
    mutation
        .prepare_owner_episodes(frozen_config.recent_episode_candidates)
        .await?;
    let captured = mutation.capture_context(frozen_config.recent_episode_candidates)?;
    assert_eq!(captured.state.as_ref(), &before);
    assert_eq!(captured.episode_candidate_limit, 5);
    let inputs = runtime.inner.runtime_db.read_for_preparation(|tx| {
        let snapshot = crate::runtime_db::input_evidence_snapshot::load_input_evidence_snapshot_tx(
            tx, &scope, &request,
        )?;
        let crate::runtime_db::input_evidence_snapshot::InputEvidenceBootstrapSnapshot::Current(
            snapshot,
        ) = snapshot
        else {
            anyhow::bail!("expected current snapshot");
        };
        snapshot
            .resident
            .with_budget(runtime.inner.input_evidence_budget.clone())?
            .capture_for_request(&request)
    })?;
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
async fn ordinary_scheduler_read_excludes_historical_context_turns() -> Result<()> {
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
    let key = Key::new(Family::Turn, "context-only-6");
    let read = mutation
        .prepare_scheduler_read(None, Default::default(), Default::default(), runtime.now())
        .await?;
    assert!(
        read.inputs.lookup(&key).is_err(),
        "an unrelated Context turn must not be captured into scheduler read"
    );
    Ok(())
}
