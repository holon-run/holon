use super::*;
use crate::runtime::resident_input_evidence::{InputEvidenceFamily, InputEvidenceKey};
use std::collections::BTreeSet;

fn scope() -> InputEvidenceScope {
    InputEvidenceScope {
        agent_id: "query-owner".into(),
        identity_incarnation: 1,
    }
}
fn selection(id: &str, after: u64) -> InputQuerySelection {
    InputQuerySelection {
        required_keys: BTreeSet::from([InputEvidenceKey::new(InputEvidenceFamily::Message, id)]),
        birth_after: Some(after),
    }
}

#[test]
fn lease_id_exhaustion_never_wraps_or_leaks_budget() -> Result<()> {
    let registry = InputQueryRegistry::default();
    let ledger = InputEvidenceBudgetLedger::new(Default::default())?;
    registry.0.next.store(u64::MAX - 1, Ordering::Relaxed);
    let last = registry.register(&scope(), 7, &selection("last", 3), &ledger)?;
    assert_eq!(last.0.id, u64::MAX - 1);
    for _ in 0..2 {
        let error = registry
            .register(&scope(), 7, &selection("overflow", 9), &ledger)
            .err()
            .context("exhausted lease ID must be rejected")?;
        assert!(error.to_string().contains("Input query lease ID exhausted"));
        assert_eq!(registry.0.next.load(Ordering::Relaxed), u64::MAX);
        assert_eq!(registry.0.slots.lock().unwrap().len(), 1);
    }
    drop(last);
    assert!(registry.0.slots.lock().unwrap().is_empty());
    Ok(())
}

#[test]
fn frozen_roles_keep_only_exact_live_owner_union_until_original_tx_finishes() -> Result<()> {
    let registry = InputQueryRegistry::default();
    let ledger = InputEvidenceBudgetLedger::new(Default::default())?;
    let first = registry.register(&scope(), 7, &selection("first", 3), &ledger)?;
    let second = registry.register(&scope(), 7, &selection("second", 9), &ledger)?;
    let old = registry.register(&scope(), 6, &selection("old", 0), &ledger)?;
    let successor = InputEvidenceScope {
        identity_incarnation: 2,
        ..scope()
    };
    let foreign = registry.register(&successor, 7, &selection("foreign", 0), &ledger)?;
    assert!(registry.validate_lease(&first, &scope(), 6).is_err());
    assert!(registry.validate_lease(&first, &successor, 7).is_err());
    assert!(InputQueryRegistry::default()
        .validate_lease(&first, &scope(), 7)
        .is_err());
    let snapshot = registry.snapshot(&scope(), 7, &ledger)?;
    assert_eq!(snapshot.selection.birth_after, Some(3));
    assert_eq!(
        snapshot.selection.required_keys,
        BTreeSet::from([
            InputEvidenceKey::new(InputEvidenceFamily::Message, "first"),
            InputEvidenceKey::new(InputEvidenceFamily::Message, "second"),
        ])
    );
    let other_ledger = InputEvidenceBudgetLedger::new(Default::default())?;
    assert!(snapshot.validate_binding(&scope(), &other_ledger).is_err());
    snapshot.validate_binding(&scope(), &ledger)?;
    drop(first);
    assert_eq!(
        registry
            .snapshot(&scope(), 7, &ledger)?
            .selection
            .birth_after,
        Some(3)
    );
    drop(snapshot);
    let remaining = registry.snapshot(&scope(), 7, &ledger)?;
    assert_eq!(remaining.selection, *second.selection());
    drop((remaining, second, old, foreign));
    assert!(registry.0.slots.lock().unwrap().is_empty());
    Ok(())
}

#[test]
fn matching_live_role_cannot_import_another_ledgers_selector() -> Result<()> {
    let registry = InputQueryRegistry::default();
    let ledger = InputEvidenceBudgetLedger::new(Default::default())?;
    let foreign_ledger = InputEvidenceBudgetLedger::new(Default::default())?;
    let local = registry.register(&scope(), 7, &selection("local", 3), &ledger)?;
    let foreign = registry.register(&scope(), 7, &selection("foreign", 0), &foreign_ledger)?;
    let error = registry.snapshot(&scope(), 7, &ledger).unwrap_err();
    assert!(error
        .to_string()
        .contains("Input query lease belongs to another ledger"));
    drop(foreign);
    let roles = registry.snapshot(&scope(), 7, &ledger)?;
    assert_eq!(roles.selection, *local.selection());
    roles.validate_binding(&scope(), &ledger)?;
    drop((roles, local));
    Ok(())
}

#[test]
fn contended_drop_reclaims_slots_and_lease_does_not_retain_registry() -> Result<()> {
    let registry = InputQueryRegistry::default();
    let ledger = InputEvidenceBudgetLedger::new(Default::default())?;
    let lease = registry.register(&scope(), 1, &selection("held", 0), &ledger)?;
    let slots = registry.0.slots.lock().unwrap();
    drop(lease);
    assert_eq!(slots.len(), 1);
    drop(slots);
    assert!(registry.snapshot(&scope(), 1, &ledger).is_ok());
    assert!(registry.0.slots.lock().unwrap().is_empty());
    let lease = registry.register(&scope(), 1, &selection("survivor", 0), &ledger)?;
    let weak = Arc::downgrade(&registry.0);
    drop(registry);
    assert!(weak.upgrade().is_none());
    assert_eq!(lease.selection(), &selection("survivor", 0));
    drop(lease);
    Ok(())
}

#[tokio::test]
async fn original_queue_writer_advances_live_sessions_and_prunes_finished_roles_without_changing_old_root(
) -> Result<()> {
    use crate::{
        runtime::{
            resident_input_evidence::InputQueryRead, scheduler::include_scheduler_brief_window,
            tests::support::LifecycleHarness,
        },
        runtime_db::input_evidence_snapshot::InputEvidenceLoadRequest,
        types::*,
    };
    let harness = LifecycleHarness::new();
    let runtime = harness.runtime();
    let message = |text: &str| {
        MessageEnvelope::new(
            "default",
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: None,
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            MessageBody::Text { text: text.into() },
        )
    };
    let (_, first) = runtime.begin_task_birth_session().await?;
    // Stage 5 (#6080): `begin_task_birth_session` registers `input_lease` via a
    // pure `DEFERRED` birth-cursor read without installing `ResidentInputEvidence.query`.
    assert!(runtime
        .inner
        .mutation_owner
        .capture()?
        .context("post-session root")?
        .input_evidence
        .as_ref()
        .context("post-session Input")?
        .query_coverage()
        .is_err());

    // Explicitly prepare `ResidentInputEvidence.query` for `first` so both the
    // pre-Stage-7 `OriginalInputQuerySource` writer-advance path and Stage 5
    // `capture_run_once` + `input_queries` role-pruning invariants are verified.
    {
        let mut mutation = runtime.begin_mutation().await?;
        let scope = mutation.input_evidence_scope();
        let selection = runtime
            .inner
            .input_queries
            .snapshot(
                &scope,
                mutation.primary_owner_epoch(),
                &runtime.inner.input_evidence_budget,
            )?
            .selection;
        let (roots, record_limit, byte_limit) = mutation.context_input_evidence_policy()?;
        let mut windows = Vec::new();
        include_scheduler_brief_window(&mut windows);
        let request = InputEvidenceLoadRequest {
            query: Some(InputQueryRead {
                selection,
                ledger: runtime.inner.input_evidence_budget.clone(),
            }),
            windows,
            mandatory_roots: roots,
            interrupted_sources: Default::default(),
            selected_completion_brief_ids: Default::default(),
            record_limit,
            byte_limit,
        };
        mutation.prepare_owner_input_request(&request, 2).await?;
    }

    let one = runtime.enqueue(message("first Input birth")).await?;
    let old = runtime
        .inner
        .mutation_owner
        .capture()?
        .context("old root")?;
    let old_inputs = old.input_evidence.as_ref().context("old Input")?;
    let original = old_inputs.query_coverage()?;
    assert!(original.born.values().any(|key| key.id == one.id));
    assert!(runtime
        .capture_run_once(&first)?
        .messages()
        .any(|msg| msg.id == one.id));
    let (_, second) = runtime.begin_task_birth_session().await?;
    drop(first);
    let two = runtime.enqueue(message("second Input birth")).await?;
    let next = runtime
        .inner
        .mutation_owner
        .capture()?
        .context("next root")?;
    let next_inputs = next.input_evidence.as_ref().context("next Input")?;
    let remaining = next_inputs.query_coverage()?;
    assert_eq!(remaining.birth_after, Some(original.birth_cursor));
    assert!(!remaining.born.values().any(|key| key.id == one.id));
    assert!(remaining.born.values().any(|key| key.id == two.id));
    remaining.validate()?;
    assert_eq!(old_inputs.query_coverage()?, original);
    let second_read = runtime.capture_run_once(&second)?;
    assert!(!second_read.messages().any(|msg| msg.id == one.id));
    assert!(second_read.messages().any(|msg| msg.id == two.id));
    drop(second_read);
    drop(second);
    runtime.enqueue(message("no live Input role")).await?;
    let final_root = runtime
        .inner
        .mutation_owner
        .capture()?
        .context("final root")?;
    let finished = final_root
        .input_evidence
        .as_ref()
        .context("final Input")?
        .query_coverage()?;
    assert_eq!(finished.birth_after, None);
    assert!(finished.required_keys.is_empty());
    assert!(
        finished.born.is_empty(),
        "accepted coverage cannot recreate a finished role"
    );
    assert!(runtime
        .inner
        .input_queries
        .0
        .slots
        .lock()
        .unwrap()
        .is_empty());
    assert_eq!(old_inputs.query_coverage()?, original);
    Ok(())
}
