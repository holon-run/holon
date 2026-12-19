use super::*;

fn evidence(reference: &str, role: ProjectionEvidenceRole) -> ProjectionEvidenceRef {
    ProjectionEvidenceRef::new(
        reference,
        role,
        ProjectionOwner::AgentLifecycle {
            agent_id: "agent-1".into(),
        },
    )
}

fn manifest(refs: Vec<ProjectionEvidenceRef>) -> ProjectionManifest {
    ProjectionManifest {
        schema_version: PROJECTION_MANIFEST_SCHEMA_VERSION,
        projector: "test".into(),
        activation_owner: ProjectionOwner::AgentLifecycle {
            agent_id: "agent-1".into(),
        },
        activation_binding: None,
        turn_id: Some("turn-1".into()),
        prompt_budget_estimated_tokens: 100,
        allocated_estimated_tokens: 20,
        diagnostics: None,
        system_sections: Vec::new(),
        context_sections: vec![ProjectionSectionManifest {
            order: 0,
            section_id: "current_input".into(),
            section_name: "current_input".into(),
            stability: PromptStability::TurnScoped,
            representation: ProjectionRepresentation::Full,
            reason: "selected_full".into(),
            requested_estimated_tokens: 20,
            allocated_estimated_tokens: 20,
            rendered_chars: 40,
            content_sha256: Some("abc".into()),
            selected_evidence_refs: refs,
            omitted_evidence_refs: Vec::new(),
        }],
        invariant_results: Vec::new(),
    }
    .evaluate()
}

fn omitted_manifest(refs: Vec<ProjectionEvidenceRef>) -> ProjectionManifest {
    let mut manifest = manifest(vec![evidence(
        "message:current",
        ProjectionEvidenceRole::CurrentInput,
    )]);
    manifest.context_sections.push(ProjectionSectionManifest {
        order: 1,
        section_id: "omitted".into(),
        section_name: "omitted".into(),
        stability: PromptStability::TurnScoped,
        representation: ProjectionRepresentation::Omitted,
        reason: "omitted_lower_priority".into(),
        requested_estimated_tokens: 20,
        allocated_estimated_tokens: 0,
        rendered_chars: 0,
        content_sha256: None,
        selected_evidence_refs: Vec::new(),
        omitted_evidence_refs: refs,
    });
    manifest.evaluate()
}

#[test]
fn history_selector_serializes_stably() {
    let recent: HistorySelector = serde_json::from_str("\"recent_turns\"").unwrap();
    let scoped: HistorySelector = serde_json::from_str("\"work_item_scoped\"").unwrap();
    assert_eq!(recent, HistorySelector::RecentTurns);
    assert_eq!(scoped, HistorySelector::WorkItemScoped);
    assert_eq!(serde_json::to_string(&recent).unwrap(), "\"recent_turns\"");
    assert_eq!(
        serde_json::to_string(&scoped).unwrap(),
        "\"work_item_scoped\""
    );
}

#[test]
fn projection_diagnostics_new_fields_are_backward_compatible() {
    let diagnostics: ProjectionDiagnostics = serde_json::from_value(serde_json::json!({
        "schema_version": 1,
        "history_selector": "recent_turns",
        "selection_reason": "legacy",
        "current_work_item_id": null,
        "input_message_count": 1,
        "input_estimated_tokens": 2,
        "input_chars": 3,
        "fallback_reason": null,
        "policy_version": "history_selector_v1"
    }))
    .unwrap();
    assert_eq!(diagnostics.history_window_limit, None);
    assert_eq!(diagnostics.projection_outcome, None);
    assert_eq!(diagnostics.invariant_results, None);
}

#[test]
fn identical_render_noop_is_not_reported_as_fallback() {
    let diagnostics = ProjectionDiagnostics::new(
        HistorySelector::WorkItemScoped,
        "identical_render",
        None,
        0,
        0,
        0,
    )
    .with_projection_outcome(ProjectionOutcome::IdenticalRenderNoop);
    assert_eq!(
        diagnostics.projection_outcome,
        Some(ProjectionOutcome::IdenticalRenderNoop)
    );
    assert_eq!(diagnostics.fallback_reason, None);
}

#[test]
fn projection_diagnostics_persist_the_six_runtime_safety_invariants() {
    let manifest = manifest(vec![evidence(
        "message:current",
        ProjectionEvidenceRole::CurrentInput,
    )]);
    let diagnostics = ProjectionDiagnostics::new(
        HistorySelector::WorkItemScoped,
        "scoped",
        Some("work-1".into()),
        1,
        1,
        1,
    )
    .with_manifest_invariants(&manifest);
    let invariant_results = diagnostics.invariant_results.unwrap();
    assert_eq!(invariant_results.len(), 6);
    assert!(!invariant_results
        .iter()
        .any(|result| result.code == "activation_binding_consistent"));
    assert!(DIAGNOSTIC_INVARIANTS.iter().all(|expected| {
        invariant_results
            .iter()
            .any(|result| result.code == *expected)
    }));
}

#[test]
fn selector_comparison_requires_same_activation() {
    let recent = manifest(vec![evidence(
        "message:current",
        ProjectionEvidenceRole::CurrentInput,
    )]);
    let scorecard = compare_history_selectors(&recent, &recent).unwrap();
    assert!(scorecard.passed);

    let mut different = recent.clone();
    different.turn_id = Some("turn-2".into());
    let scorecard = compare_history_selectors(&recent, &different).unwrap();
    assert!(!scorecard.passed);
    assert!(scorecard.assertions.iter().any(|assertion| {
        assertion.code == "selector_comparison_same_activation"
            && assertion.status == ProjectionInvariantStatus::Fail
    }));
}

#[test]
fn restart_rebuild_is_byte_equivalent() {
    let before = manifest(vec![
        evidence("message:current", ProjectionEvidenceRole::CurrentInput),
        evidence("message:prior", ProjectionEvidenceRole::DirectPredecessor),
    ]);
    let rebuilt: ProjectionManifest =
        serde_json::from_str(&before.canonical_json().unwrap()).unwrap();

    assert_eq!(
        before.canonical_json().unwrap(),
        rebuilt.canonical_json().unwrap()
    );
    assert_eq!(
        before.byte_sha256().unwrap(),
        rebuilt.byte_sha256().unwrap()
    );
}

#[test]
fn evaluate_detects_manifest_invariant_violations() {
    let duplicate_ref = {
        let current = evidence("message:current", ProjectionEvidenceRole::CurrentInput);
        manifest(vec![current.clone(), current])
    };
    let wrong_owner = {
        let mut current = evidence("message:current", ProjectionEvidenceRole::CurrentInput);
        current.owner = ProjectionOwner::WorkItem {
            work_item_id: "other".into(),
        };
        manifest(vec![current])
    };
    let owner_binding_mismatch = {
        let mut built = manifest(vec![evidence(
            "message:current",
            ProjectionEvidenceRole::CurrentInput,
        )]);
        built.activation_binding = Some(ProjectionBindingSummary {
            source_message_id: "message:current".into(),
            turn_id: "turn-1".into(),
            owner: None,
            work_item_id: Some("work-1".into()),
            claimed_work_revision: Some(1),
        });
        built.evaluate()
    };
    let missing_current_input =
        manifest(vec![evidence("turn:prior", ProjectionEvidenceRole::Turn)]);
    let missing_direct_predecessor = omitted_manifest(vec![evidence(
        "message:prior",
        ProjectionEvidenceRole::DirectPredecessor,
    )]);
    let cross_owner_leakage = {
        let mut leaked = evidence("message:foreign", ProjectionEvidenceRole::Supporting);
        leaked.owner = ProjectionOwner::Conversation {
            interaction_id: "other-interaction".into(),
        };
        manifest(vec![
            evidence("message:current", ProjectionEvidenceRole::CurrentInput),
            leaked,
        ])
    };

    for (case, evaluated, expected_code) in [
        ("duplicate_ref", duplicate_ref, "canonical_evidence_unique"),
        ("wrong_owner", wrong_owner, "evidence_owner_consistent"),
        (
            "owner_binding_mismatch",
            owner_binding_mismatch,
            "activation_binding_consistent",
        ),
        (
            "missing_current_input",
            missing_current_input,
            "current_input_retained",
        ),
        (
            "missing_direct_predecessor",
            missing_direct_predecessor,
            "direct_predecessor_retained",
        ),
        (
            "cross_owner_leakage",
            cross_owner_leakage,
            "evidence_owner_consistent",
        ),
    ] {
        assert!(
            evaluated.invariant_results.iter().any(|result| {
                result.code == expected_code && result.status == ProjectionInvariantStatus::Fail
            }),
            "case={case}: expected failing invariant {expected_code}"
        );
    }
}

#[test]
fn self_test_detects_non_monotonic_budget_projection() {
    let larger = manifest(vec![evidence(
        "message:current",
        ProjectionEvidenceRole::CurrentInput,
    )]);
    let mut smaller = manifest(vec![
        evidence("message:current", ProjectionEvidenceRole::CurrentInput),
        evidence("brief:new", ProjectionEvidenceRole::Result),
    ]);
    smaller.prompt_budget_estimated_tokens = 50;

    assert_eq!(
        compare_budget_monotonicity(&larger, &smaller).status,
        ProjectionInvariantStatus::Fail
    );
}

#[test]
fn reference_pointers_and_scoped_owner_consistency_preserve_guardrails() {
    let current_owner = ProjectionOwner::WorkItem {
        work_item_id: "wi-current".into(),
    };
    let foreign_owner = ProjectionOwner::WorkItem {
        work_item_id: "wi-foreign".into(),
    };

    // 1. Lightweight `Reference` pointers (e.g. `work_item_ref` / `associated_work_item`
    //    / `owner` / pointer-only `reply_source_ref`) may co-exist across sections with
    //    canonical projections without tripping `canonical_evidence_unique`, while
    //    cross-owner refs in agent-wide inventory sections pass `evidence_owner_consistent`.
    let mut sections = vec![
        ProjectionSectionManifest {
            order: 0,
            section_id: "current_input".into(),
            section_name: "current_input".into(),
            stability: PromptStability::TurnScoped,
            representation: ProjectionRepresentation::Full,
            reason: "required".into(),
            requested_estimated_tokens: 10,
            allocated_estimated_tokens: 10,
            rendered_chars: 10,
            content_sha256: Some("a".into()),
            selected_evidence_refs: vec![ProjectionEvidenceRef::new(
                "message:current",
                ProjectionEvidenceRole::CurrentInput,
                current_owner.clone(),
            )],
            omitted_evidence_refs: Vec::new(),
        },
        ProjectionSectionManifest {
            order: 1,
            section_id: "current_work_item".into(),
            section_name: "current_work_item".into(),
            stability: PromptStability::TurnScoped,
            representation: ProjectionRepresentation::Full,
            reason: "selected".into(),
            requested_estimated_tokens: 10,
            allocated_estimated_tokens: 10,
            rendered_chars: 10,
            content_sha256: Some("b".into()),
            selected_evidence_refs: vec![ProjectionEvidenceRef::new(
                "work_item:wi-current",
                ProjectionEvidenceRole::WorkItemState,
                current_owner.clone(),
            )],
            omitted_evidence_refs: Vec::new(),
        },
        ProjectionSectionManifest {
            order: 2,
            section_id: "active_tasks".into(),
            section_name: "active_tasks".into(),
            stability: PromptStability::TurnScoped,
            representation: ProjectionRepresentation::Full,
            reason: "selected".into(),
            requested_estimated_tokens: 10,
            allocated_estimated_tokens: 10,
            rendered_chars: 10,
            content_sha256: Some("c".into()),
            selected_evidence_refs: vec![
                ProjectionEvidenceRef::new(
                    "task:task-1",
                    ProjectionEvidenceRole::Lifecycle,
                    foreign_owner.clone(),
                ),
                ProjectionEvidenceRef::new(
                    "work_item:wi-current",
                    ProjectionEvidenceRole::Reference,
                    current_owner.clone(),
                ),
                ProjectionEvidenceRef::new(
                    "work_item:wi-foreign",
                    ProjectionEvidenceRole::Reference,
                    foreign_owner.clone(),
                ),
            ],
            omitted_evidence_refs: Vec::new(),
        },
    ];
    let ok_manifest = ProjectionManifest {
        schema_version: PROJECTION_MANIFEST_SCHEMA_VERSION,
        projector: "context_sections_v1".into(),
        activation_owner: current_owner.clone(),
        activation_binding: None,
        turn_id: None,
        prompt_budget_estimated_tokens: 100,
        allocated_estimated_tokens: 30,
        diagnostics: None,
        system_sections: Vec::new(),
        context_sections: sections.clone(),
        invariant_results: Vec::new(),
    }
    .evaluate();
    for code in ["canonical_evidence_unique", "evidence_owner_consistent"] {
        let found = ok_manifest
            .invariant_results
            .iter()
            .find(|r| r.code == code)
            .unwrap();
        assert_eq!(
            found.status,
            ProjectionInvariantStatus::Pass,
            "{code} failed unexpectedly: {:?}",
            found.details
        );
    }

    // 2. A foreign owner inside an activation-owned section (such as
    //    `continuation_anchor`) still fails `evidence_owner_consistent`.
    sections.push(ProjectionSectionManifest {
        order: 3,
        section_id: "continuation_anchor".into(),
        section_name: "continuation_anchor".into(),
        stability: PromptStability::TurnScoped,
        representation: ProjectionRepresentation::Full,
        reason: "selected".into(),
        requested_estimated_tokens: 10,
        allocated_estimated_tokens: 10,
        rendered_chars: 10,
        content_sha256: Some("d".into()),
        selected_evidence_refs: vec![ProjectionEvidenceRef::new(
            "message:foreign-anchor",
            ProjectionEvidenceRole::Supporting,
            foreign_owner,
        )],
        omitted_evidence_refs: Vec::new(),
    });
    let bad_owner_manifest = ProjectionManifest {
        schema_version: PROJECTION_MANIFEST_SCHEMA_VERSION,
        projector: "context_sections_v1".into(),
        activation_owner: current_owner,
        activation_binding: None,
        turn_id: None,
        prompt_budget_estimated_tokens: 100,
        allocated_estimated_tokens: 40,
        diagnostics: None,
        system_sections: Vec::new(),
        context_sections: sections,
        invariant_results: Vec::new(),
    }
    .evaluate();
    let owner_inv = bad_owner_manifest
        .invariant_results
        .iter()
        .find(|r| r.code == "evidence_owner_consistent")
        .unwrap();
    assert_eq!(owner_inv.status, ProjectionInvariantStatus::Fail);
    assert!(owner_inv
        .details
        .iter()
        .any(|d| d.contains("message:foreign-anchor")));
}
