//! Phase-one attribution harness for Input reference-closure preparation.
//! Exact assertions use the per-run thread-local summary (parallel-safe);
//! the shared content-free stage counters get lower-bound checks only.

use super::*;
use crate::diagnostics::attribution;
use crate::runtime_db::context_inputs::ContextDurableRead;

fn stage_count(name: &str) -> u64 {
    attribution::snapshot()
        .into_iter()
        .find(|stage| stage.name == name)
        .map(|stage| stage.count)
        .unwrap_or(0)
}

fn seeded(messages: &[(String, usize)]) -> Result<(tempfile::TempDir, RuntimeDb)> {
    let (directory, db) = fresh()?;
    db.transaction(|tx| {
        for (id, pad) in messages {
            let mut value = message(id);
            if let MessageBody::Text { text } = &mut value.body {
                *text = format!("{id}{}", "x".repeat(*pad));
            }
            let (committed, _) = append_message_tx(tx, &value)?;
            register_committed_input_evidence_tx(
                tx,
                &scope(),
                &[CanonicalInputEvidence::Message(committed)],
            )?;
        }
        Ok(())
    })?;
    Ok((directory, db))
}

fn exact_roots(ids: &[&str]) -> InputEvidenceLoadRequest {
    InputEvidenceLoadRequest {
        query: None,
        selected_completion_brief_ids: Default::default(),
        interrupted_sources: Default::default(),
        windows: Vec::new(),
        mandatory_roots: ids
            .iter()
            .map(|id| Key::new(Family::Message, *id))
            .collect(),
        record_limit: 1024,
        byte_limit: 1024 * 1024,
    }
}

fn prepare_context(
    db: &RuntimeDb,
    request: &InputEvidenceLoadRequest,
) -> Result<ResidentInputEvidence> {
    db.transaction(|tx| {
        let read = ContextDurableRead::new(tx, "agent-a").scope_read()?;
        prepare_named_input_evidence_tx(tx, &scope(), request, &read)
    })
}

#[test]
fn context_read_attributes_families_sources_and_closure() -> Result<()> {
    let (_directory, db) = seeded(&[
        ("msg-a".into(), 32),
        ("msg-b".into(), 32),
        ("msg-c".into(), 32),
    ])?;
    let before = stage_count("db.input.prepare.source.context");
    let resident = prepare_context(&db, &exact_roots(&["msg-a", "msg-b", "msg-c"]))?;
    assert_eq!(resident.capture()?.records.len(), 3);
    let run = prepare_attribution::take_last_run().expect("published run");
    assert_eq!(run.source, "context");
    assert_eq!(run.roots, 3);
    assert_eq!(run.records, 3);
    assert!(run.edges >= run.records);
    assert!(
        run.duplicate_edges >= 1,
        "overlapping seed paths are attributed"
    );
    assert_eq!(run.family_records.get("message"), Some(&3));
    let message_bytes = run
        .family_payload_bytes
        .get("message")
        .copied()
        .unwrap_or(0);
    assert!(message_bytes >= 3 * 32);
    assert!(run.resident_bytes >= message_bytes);
    assert_eq!(
        run.qualification_backfills, 0,
        "committed-writer seeding needs no qualification backfill"
    );
    assert_eq!(run.dominant_family(), Some("message"));
    assert!(stage_count("db.input.prepare.source.context") >= before + 1);
    Ok(())
}

#[test]
fn owner_change_bootstrap_prepare_is_attributed() -> Result<()> {
    let (_directory, db) = seeded(&[("msg-a".into(), 16)])?;
    let before = stage_count("db.input.prepare.source.owner_change");
    let prepared = db.transaction(|tx| {
        prepare_input_evidence_snapshot_tx(tx, &scope(), &exact_roots(&["msg-a"]))
    })?;
    assert!(matches!(
        prepared,
        InputEvidenceBootstrapSnapshot::Current(_)
    ));
    let run = prepare_attribution::take_last_run().expect("published run");
    assert_eq!(run.source, "owner_change");
    assert_eq!(run.records, 1);
    assert!(stage_count("db.input.prepare.source.owner_change") >= before + 1);
    Ok(())
}

#[test]
fn upgraded_first_delivery_reads_canonical_ownership_without_backfill() -> Result<()> {
    let (_directory, db) = legacy(|tx| {
        append_message_tx(tx, &message("legacy-msg"))?;
        Ok(())
    })?;
    let prepared = db.transaction(|tx| {
        prepare_input_evidence_snapshot_tx(tx, &scope(), &exact_roots(&["legacy-msg"]))
    })?;
    assert!(matches!(
        prepared,
        InputEvidenceBootstrapSnapshot::Current(_)
    ));
    let run = prepare_attribution::take_last_run().expect("published run");
    assert_eq!(run.source, "owner_change");
    assert_eq!(run.records, 1);
    assert_eq!(
        run.qualification_backfills, 0,
        "delivery must not backfill ownership already established by migration"
    );
    Ok(())
}

#[test]
fn scope_read_prepare_distinguishes_generic_and_validated_recovery() -> Result<()> {
    let (_directory, db) = seeded(&[("msg-a".into(), 16)])?;
    let request = exact_roots(&["msg-a"]);
    db.transaction(|tx| {
        let read = ContextDurableRead::new(tx, "agent-a").scope_read()?;
        prepare_input_evidence_with_scope_read_tx(
            tx,
            &scope(),
            request.borrowed(),
            crate::runtime::versioned_domain::ScopeLiveness::ActiveOnly,
            read,
        )
    })?;
    assert_eq!(
        prepare_attribution::take_last_run()
            .expect("published run")
            .source,
        "generic"
    );
    let request = exact_roots(&["msg-a"]);
    db.transaction(|tx| {
        let read = ContextDurableRead::new(tx, "agent-a").scope_read()?;
        prepare_input_evidence_with_scope_read_tx(
            tx,
            &scope(),
            request.borrowed(),
            crate::runtime::versioned_domain::ScopeLiveness::ActiveOrDeletingRecovery,
            read,
        )
    })?;
    assert_eq!(
        prepare_attribution::take_last_run()
            .expect("published run")
            .source,
        "validated_recovery"
    );
    Ok(())
}

#[test]
fn growth_fixtures_attribute_width_and_single_payload_separately() -> Result<()> {
    let width: Vec<(String, usize)> = (0..48)
        .map(|index| (format!("wide-{index:03}"), 64))
        .collect();
    let (_directory, db) = seeded(&width)?;
    let ids: Vec<String> = width.iter().map(|(id, _)| id.clone()).collect();
    let refs: Vec<&str> = ids.iter().map(String::as_str).collect();
    prepare_context(&db, &exact_roots(&refs))?;
    let wide = prepare_attribution::take_last_run().expect("published run");
    assert_eq!(wide.records, 48);
    let wide_bytes = wide
        .family_payload_bytes
        .get("message")
        .copied()
        .unwrap_or(0);
    assert!(wide_bytes >= 48 * 64 && wide_bytes < 48 * 1024);

    let (_directory, db) = seeded(&[("heavy".into(), 256 * 1024)])?;
    prepare_context(&db, &exact_roots(&["heavy"]))?;
    let heavy = prepare_attribution::take_last_run().expect("published run");
    assert_eq!(heavy.records, 1);
    let heavy_bytes = heavy
        .family_payload_bytes
        .get("message")
        .copied()
        .unwrap_or(0);
    assert!(heavy_bytes >= 256 * 1024);
    // The harness distinguishes "many records" from "one large body" shapes.
    assert!(heavy_bytes > wide_bytes);
    Ok(())
}

#[test]
fn limit_rejected_prepare_attempt_is_still_attributed() -> Result<()> {
    let (_directory, db) = seeded(&[("msg-a".into(), 16)])?;
    // Root-only context reads treat request byte_limit as advisory at the DB
    // layer, so the deterministic in-prepare budget rejection is the qualified
    // input-history window limit. It fails after the attempt's attribution
    // begins, so the source stage still counts the rejected attempt.
    let mut request = exact_roots(&[]);
    request.windows = vec![InputWindowRequest {
        selector: InputWindowSelector::RecentBriefs,
        limit: InputWindowSelector::RecentBriefs.maximum_candidates() + 1,
    }];
    let before = stage_count("db.input.prepare.source.generic");
    let error = db
        .transaction(|tx| {
            let read = ContextDurableRead::new(tx, "agent-a").scope_read()?;
            prepare_input_evidence_with_scope_read_tx(
                tx,
                &scope(),
                request.borrowed(),
                crate::runtime::versioned_domain::ScopeLiveness::ActiveOnly,
                read,
            )
        })
        .err()
        .context("over-limit window is rejected")?;
    assert!(error.to_string().contains("input history limit"));
    assert!(
        stage_count("db.input.prepare.source.generic") >= before + 1,
        "a rejected attempt is still attributed to its source stage"
    );
    Ok(())
}

#[test]
fn empty_selection_reports_unknown_family_attribution() -> Result<()> {
    let (_directory, db) = seeded(&[("msg-a".into(), 16)])?;
    prepare_context(&db, &exact_roots(&[]))?;
    let run = prepare_attribution::take_last_run().expect("published run");
    assert_eq!(run.records, 0);
    assert!(run.family_payload_bytes.is_empty());
    assert_eq!(run.dominant_family(), None);
    Ok(())
}

#[test]
fn recovery_chain_depth_expands_a_single_root_into_full_lineage() -> Result<()> {
    let (_directory, db, latest) = provider_lineage_fixture()?;
    let wanted = provider_lineage_request(&latest);
    let _snapshot =
        current(db.transaction(|tx| prepare_input_evidence_snapshot_tx(tx, &scope(), &wanted))?);
    let run = prepare_attribution::take_last_run().expect("published run");
    assert_eq!(run.source, "owner_change");
    // Depth dimension: one root closes over the whole provider-recovery
    // chain (3 messages, 2 turns, 2 attempts, 2 outcomes) instead of a
    // single flat record.
    assert_eq!(run.roots, 1);
    assert!(
        run.records >= 9,
        "recovery lineage should expand records, got {run:?}"
    );
    for family in ["attempt", "outcome", "turn"] {
        assert!(
            run.family_records.contains_key(family),
            "family {family} missing from {run:?}"
        );
    }
    Ok(())
}

#[test]
fn history_window_bounds_the_closure_selection_size() -> Result<()> {
    let (_directory, db) = fresh()?;
    // Six qualified turns, each closing over exactly one message.
    db.transaction(|tx| {
        for index in 0..6usize {
            let message_id = format!("window-message-{index}");
            let turn_id = format!("window-turn-{index}");
            let mut trigger = message(&message_id);
            trigger.turn_id = Some(turn_id.clone());
            let (committed, _) = append_message_tx(tx, &trigger)?;
            let mut turn = TurnRecord::new("agent-a", &turn_id, index as u64 + 1);
            turn.owner = Some(TurnOwner::AgentLifecycle {
                agent_id: "agent-a".into(),
            });
            turn.input_message_ids = vec![message_id.clone()];
            upsert_turn_record_tx(tx, &turn)?;
            let turn_record = ContextDurableRead::new(tx, "agent-a")
                .turn_by_id(&turn_id)?
                .context("fixture turn")?;
            register_committed_input_evidence_tx(
                tx,
                &scope(),
                &[
                    CanonicalInputEvidence::Message(committed),
                    CanonicalInputEvidence::Turn(turn_record),
                ],
            )?;
        }
        Ok(())
    })?;
    let windowed = |limit: usize| InputEvidenceLoadRequest {
        query: None,
        windows: vec![InputWindowRequest {
            selector: InputWindowSelector::GlobalTurns,
            limit,
        }],
        mandatory_roots: Default::default(),
        selected_completion_brief_ids: Default::default(),
        interrupted_sources: Default::default(),
        record_limit: 64,
        byte_limit: 1024 * 1024,
    };
    db.transaction(|tx| {
        let read = ContextDurableRead::new(tx, "agent-a").scope_read()?;
        prepare_input_evidence_with_scope_read_tx(
            tx,
            &scope(),
            windowed(3).borrowed(),
            crate::runtime::versioned_domain::ScopeLiveness::ActiveOnly,
            read,
        )
    })?;
    let bounded = prepare_attribution::take_last_run().expect("published run");
    // The window picks the three newest turns; the closure then adds each
    // turn's input message, so the run reports both selected roots and the
    // actual record count.
    assert_eq!(bounded.roots, 3);
    assert_eq!(bounded.records, 6);
    db.transaction(|tx| {
        let read = ContextDurableRead::new(tx, "agent-a").scope_read()?;
        prepare_input_evidence_with_scope_read_tx(
            tx,
            &scope(),
            windowed(6).borrowed(),
            crate::runtime::versioned_domain::ScopeLiveness::ActiveOnly,
            read,
        )
    })?;
    let full = prepare_attribution::take_last_run().expect("published run");
    assert_eq!(full.roots, 6);
    assert_eq!(full.records, 12);
    Ok(())
}

#[test]
fn owner_change_source_override_attributes_to_owner_change() -> Result<()> {
    let (_directory, db) = seeded(&[("msg-owner-change".into(), 24)])?;
    let before = stage_count("db.input.prepare.source.owner_change");
    let request = exact_roots(&["msg-owner-change"]);
    db.transaction(|tx| {
        let read = ContextDurableRead::new(tx, "agent-a").scope_read()?;
        load_input_evidence_with_scope_read_for_source_tx(
            tx,
            &scope(),
            request.borrowed(),
            crate::runtime::versioned_domain::ScopeLiveness::ActiveOnly,
            read,
            Some(InputPreparationSource::OwnerChange),
        )
    })?;
    let run = prepare_attribution::take_last_run().expect("published run");
    assert_eq!(run.source, "owner_change");
    assert_eq!(run.records, 1);
    assert!(stage_count("db.input.prepare.source.owner_change") >= before + 1);
    Ok(())
}

#[test]
fn batched_prefetch_handles_multi_batch_families_tombstones_and_large_tool_projection() -> Result<()>
{
    let (_directory, db) = fresh()?;
    let total_messages = INPUT_PREPARE_PREFETCH_BATCH_SIZE + 14;
    let mut message_ids = Vec::with_capacity(total_messages);
    let mut large_tool = tool();
    large_tool.id = "tool-batched-large".into();
    large_tool.turn_id = Some("turn-batched".into());

    db.transaction(|tx| {
        let mut canonical_records = Vec::new();
        for idx in 0..total_messages {
            let id = format!("batch-msg-{idx:03}");
            message_ids.push(id.clone());
            let (committed, _) = append_message_tx(tx, &message(&id))?;
            canonical_records.push(CanonicalInputEvidence::Message(committed));
        }
        let (pruned_msg, _) = append_message_tx(tx, &message("batch-msg-pruned"))?;
        canonical_records.push(CanonicalInputEvidence::Message(pruned_msg));

        insert_tool_evidence_tx(tx, &large_tool)?;
        let mut turn = TurnRecord::new("agent-a", "turn-batched", 1);
        turn.owner = Some(TurnOwner::AgentLifecycle {
            agent_id: "agent-a".into(),
        });
        turn.input_message_ids = vec!["batch-msg-pruned".into()];
        turn.tool_execution_ids = vec![large_tool.id.clone()];
        upsert_turn_record_tx(tx, &turn)?;
        let turn_record = ContextDurableRead::new(tx, "agent-a")
            .turn_by_id("turn-batched")?
            .context("fixture turn")?;
        canonical_records.push(CanonicalInputEvidence::Turn(turn_record));
        canonical_records.push(CanonicalInputEvidence::ToolExecution(large_tool.clone()));

        register_committed_input_evidence_tx(tx, &scope(), &canonical_records)?;
        prune_input_evidence_for_test_tx(
            tx,
            &scope(),
            &[Key::new(Family::Message, "batch-msg-pruned")],
        )?;
        Ok(())
    })?;

    let mandatory_roots: BTreeSet<Key> = message_ids
        .iter()
        .map(|id| Key::new(Family::Message, id))
        .collect();
    let request = InputEvidenceLoadRequest {
        query: None,
        selected_completion_brief_ids: Default::default(),
        interrupted_sources: Default::default(),
        windows: vec![InputWindowRequest {
            selector: InputWindowSelector::GlobalTurns,
            limit: 4,
        }],
        mandatory_roots,
        record_limit: 1024,
        byte_limit: 4 * 1024 * 1024,
    };

    let prepared = db.transaction(|tx| {
        let read = ContextDurableRead::new(tx, "agent-a").scope_read()?;
        load_input_evidence_with_scope_read_for_source_tx(
            tx,
            &scope(),
            request.borrowed(),
            crate::runtime::versioned_domain::ScopeLiveness::ActiveOnly,
            read,
            Some(InputPreparationSource::OwnerChange),
        )
    })?;
    let snapshot = current(prepared);
    let captured = snapshot.resident.capture()?;
    // 270 live messages + 1 turn + 1 projected tool = 272 records; pruned message is unavailable.
    assert_eq!(captured.records.len(), total_messages + 2);
    assert!(captured
        .unavailable
        .contains(&Key::new(Family::Message, "batch-msg-pruned")));
    let tool_entry = captured
        .records
        .iter()
        .find(|entry| entry.locator.key == Key::new(Family::ToolExecution, "tool-batched-large"))
        .context("projected tool missing")?;
    assert!(
        tool_entry.resident_bytes < 4096,
        "projected tool must remain bounded in memory (got {} bytes)",
        tool_entry.resident_bytes
    );

    // Confirm SQLite uses index SEARCH (not table SCAN) for batched IN (...) lookups.
    let conn = db.connection()?;
    for (label, sql) in [
        (
            "tombstones",
            "EXPLAIN QUERY PLAN SELECT record_id FROM input_evidence_prune_tombstones \
             WHERE agent_id='agent-a' AND identity_incarnation=1 AND family='message' \
             AND record_id IN ('batch-msg-000','batch-msg-001')",
        ),
        (
            "messages",
            "EXPLAIN QUERY PLAN SELECT evidence_id, payload_json FROM messages \
             WHERE agent_id='agent-a' AND evidence_id IN ('batch-msg-000','batch-msg-001')",
        ),
        (
            "turn_records",
            "EXPLAIN QUERY PLAN SELECT turn_id, payload_json FROM turn_records \
             WHERE agent_id='agent-a' AND turn_id IN ('turn-batched')",
        ),
        (
            "tool_executions",
            "EXPLAIN QUERY PLAN SELECT evidence_id, payload_json FROM tool_executions \
             WHERE agent_id='agent-a' AND evidence_id IN ('tool-batched-large')",
        ),
    ] {
        let mut stmt = conn.prepare(sql)?;
        let plans: Vec<String> = stmt
            .query_map([], |row| row.get::<_, String>(3))?
            .collect::<rusqlite::Result<_>>()?;
        assert!(
            plans.iter().any(|p| p.contains("SEARCH")),
            "{label} plan should use index SEARCH, got: {plans:?}"
        );
        assert!(
            !plans.iter().any(|p| p.starts_with("SCAN ")),
            "{label} plan must not table-SCAN, got: {plans:?}"
        );
    }
    Ok(())
}

#[test]
fn coverage_miss_attributes_separately_and_incrementally_reuses_resident_closure() -> Result<()> {
    let (_directory, db) = fresh()?;
    let total_initial = 32usize;
    let mut initial_ids = Vec::with_capacity(total_initial);
    db.transaction(|tx| {
        let proof = native_birth::NativeInputWriteProof::prepare_tx(tx, &scope(), |visit| {
            for idx in 0..=total_initial {
                visit(Family::Message, &format!("inc-msg-{idx:03}"))?;
            }
            Ok(())
        })?
        .expect("ownership schema installed");
        let mut canonical = Vec::with_capacity(total_initial + 1);
        for idx in 0..=total_initial {
            let id = format!("inc-msg-{idx:03}");
            if idx < total_initial {
                initial_ids.push(id.clone());
            }
            let (stored, _) = append_message_tx(tx, &message(&id))?;
            canonical.push(CanonicalInputEvidence::Message(stored));
        }
        let mut delta = register_committed_input_evidence_tx(tx, &scope(), &canonical)?;
        proof.finish_delta_tx(tx, &mut delta)?;
        Ok(())
    })?;

    let base_request = InputEvidenceLoadRequest {
        query: None,
        selected_completion_brief_ids: Default::default(),
        interrupted_sources: Default::default(),
        windows: Vec::new(),
        mandatory_roots: initial_ids
            .iter()
            .map(|id| Key::new(Family::Message, id))
            .collect(),
        record_limit: 512,
        byte_limit: 4 * 1024 * 1024,
    };
    let base_snapshot = db.read_for_preparation(|tx| {
        let read = ContextDurableRead::new(tx, "agent-a").scope_read()?;
        load_input_evidence_with_scope_read_for_source_tx(
            tx,
            &scope(),
            base_request.borrowed(),
            crate::runtime::versioned_domain::ScopeLiveness::ActiveOnly,
            read,
            Some(InputPreparationSource::OwnerChange),
        )
    })?;
    let base_resident = current(base_snapshot).resident;
    assert!(base_resident.incremental_fence().0.is_some());

    let mut expanded_request = base_request.clone();
    expanded_request.mandatory_roots.insert(Key::new(
        Family::Message,
        format!("inc-msg-{total_initial:03}"),
    ));

    let owner_before = stage_count("db.input.prepare.source.owner_change");
    let coverage_before = stage_count("db.input.prepare.source.coverage_miss");
    let fingerprint_before = stage_count("db.input.prepare.op.fingerprint_read");

    let incremental_snapshot = db.read_for_preparation(|tx| {
        let read = ContextDurableRead::new(tx, "agent-a").scope_read()?;
        load_input_evidence_incremental_with_scope_read_tx(
            tx,
            &scope(),
            Some(&base_resident),
            expanded_request.borrowed(),
            crate::runtime::versioned_domain::ScopeLiveness::ActiveOnly,
            read,
            Some(InputPreparationSource::CoverageMiss),
        )
    })?;
    let run = prepare_attribution::take_last_run().expect("published run");
    assert_eq!(run.source, "coverage_miss");
    assert_eq!(run.records, (total_initial + 1) as u64);
    assert!(stage_count("db.input.prepare.source.coverage_miss") >= coverage_before + 1);
    assert_eq!(
        stage_count("db.input.prepare.source.owner_change"),
        owner_before,
        "coverage_miss must not increment owner_change stage"
    );
    let fingerprint_delta =
        stage_count("db.input.prepare.op.fingerprint_read").saturating_sub(fingerprint_before);
    assert!(
        fingerprint_delta <= 2,
        "incremental coverage miss should only fingerprint-query the 1 missing root, got {fingerprint_delta}"
    );

    let full_snapshot = db.read_for_preparation(|tx| {
        let read = ContextDurableRead::new(tx, "agent-a").scope_read()?;
        load_input_evidence_with_scope_read_for_source_tx(
            tx,
            &scope(),
            expanded_request.borrowed(),
            crate::runtime::versioned_domain::ScopeLiveness::ActiveOnly,
            read,
            Some(InputPreparationSource::OwnerChange),
        )
    })?;
    let inc_captured = current(incremental_snapshot).resident.capture()?;
    let full_captured = current(full_snapshot).resident.capture()?;
    assert_eq!(inc_captured.records, full_captured.records);
    assert_eq!(inc_captured.unavailable, full_captured.unavailable);
    assert_eq!(
        inc_captured.message_turn_keys,
        full_captured.message_turn_keys
    );

    // Out-of-band prune invalidates the incremental fence so stale resident records are
    // never served from base_resident: mandatory root lookup observes the tombstone, and
    // loading the remaining roots drops the pruned record.
    let pruned_key = Key::new(Family::Message, "inc-msg-000");
    db.transaction(|tx| {
        prune_input_evidence_for_test_tx(tx, &scope(), std::slice::from_ref(&pruned_key))?;
        Ok(())
    })?;
    db.evidence_cache()
        .evict_scoped_keys(&scope(), std::slice::from_ref(&pruned_key));
    let mandatory_err = db
        .read_for_preparation(|tx| {
            let read = ContextDurableRead::new(tx, "agent-a").scope_read()?;
            load_input_evidence_incremental_with_scope_read_tx(
                tx,
                &scope(),
                Some(&base_resident),
                expanded_request.borrowed(),
                crate::runtime::versioned_domain::ScopeLiveness::ActiveOnly,
                read,
                Some(InputPreparationSource::CoverageMiss),
            )
        })
        .expect_err("pruned mandatory root must not be served from stale base_resident");
    assert!(
        mandatory_err
            .to_string()
            .contains("mandatory input evidence is unavailable"),
        "unexpected error: {mandatory_err:#}"
    );
    let mut remaining_request = expanded_request.clone();
    remaining_request.mandatory_roots.remove(&pruned_key);
    let post_prune = db.read_for_preparation(|tx| {
        let read = ContextDurableRead::new(tx, "agent-a").scope_read()?;
        load_input_evidence_incremental_with_scope_read_tx(
            tx,
            &scope(),
            Some(&base_resident),
            remaining_request.borrowed(),
            crate::runtime::versioned_domain::ScopeLiveness::ActiveOnly,
            read,
            Some(InputPreparationSource::CoverageMiss),
        )
    })?;
    let post_prune_captured = current(post_prune).resident.capture()?;
    assert!(!post_prune_captured
        .records
        .iter()
        .any(|record| record.locator.key == pruned_key));
    Ok(())
}
