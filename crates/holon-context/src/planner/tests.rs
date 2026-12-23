use crate::{PromptLayout, PromptSection, PromptStability};

use super::*;

fn prompt_section(id: &str, body: &str) -> PromptSection {
    PromptSection {
        name: id.to_string(),
        id: id.to_string(),
        content: body.to_string(),
        stability: PromptStability::TurnScoped,
        layout: PromptLayout::ScopedSuffix,
    }
}

fn policy(
    pinned: bool,
    priority: RetentionPriority,
    drop_tier: DropTier,
    render_order: u16,
) -> ContextCandidatePolicy {
    ContextCandidatePolicy {
        pinned,
        priority,
        drop_tier,
        render_order,
    }
}

#[test]
fn preserves_all_pinned_compact_representations_at_minimum_budget() {
    let candidates = ["current_input", "current_work_item", "continuation_anchor"]
        .into_iter()
        .enumerate()
        .map(|(index, id)| {
            ContextCandidate::new(
                prompt_section(id, &"full ".repeat(80)),
                Some(prompt_section(id, "compact truth")),
                policy(
                    true,
                    RetentionPriority::Critical,
                    DropTier::Last,
                    index as u16,
                ),
            )
        })
        .collect::<Vec<_>>();
    let minimum = candidates
        .iter()
        .map(|candidate| estimate_section_tokens(candidate.compact.as_ref().unwrap()))
        .sum();

    let plan = plan_context(candidates, minimum).unwrap();

    assert_eq!(plan.sections.len(), 3);
    assert!(plan
        .evidence
        .decisions
        .iter()
        .all(|decision| decision.outcome == ContextPlanOutcome::Compact));
    assert_eq!(plan.evidence.allocated_estimated_tokens, minimum);
}

#[test]
fn fails_closed_when_pinned_minimum_exceeds_budget() {
    let candidate = ContextCandidate::new(
        prompt_section("current_input", "full input"),
        Some(prompt_section("current_input", "minimum input")),
        policy(true, RetentionPriority::Critical, DropTier::Last, 0),
    );
    let minimum = estimate_section_tokens(candidate.compact.as_ref().unwrap());

    let error = plan_context(vec![candidate], minimum - 1).unwrap_err();

    assert_eq!(
        error,
        ContextPlanningError::PinnedMinimumOverBudget {
            budget_estimated_tokens: minimum - 1,
            pinned_minimum_estimated_tokens: minimum,
        }
    );
}

#[test]
fn candidate_input_order_does_not_change_plan_or_render_order() {
    let candidates = vec![
        ContextCandidate::new(
            prompt_section("beta", "beta"),
            None,
            policy(false, RetentionPriority::Normal, DropTier::Normal, 20),
        ),
        ContextCandidate::new(
            prompt_section("alpha", "alpha"),
            None,
            policy(false, RetentionPriority::Normal, DropTier::Normal, 10),
        ),
    ];
    let budget = candidates
        .iter()
        .map(|candidate| estimate_section_tokens(&candidate.full))
        .sum();

    let forward = plan_context(candidates.clone(), budget).unwrap();
    let reverse = plan_context(candidates.into_iter().rev().collect(), budget).unwrap();

    assert_eq!(forward.evidence, reverse.evidence);
    assert_eq!(
        forward
            .sections
            .iter()
            .map(|section| section.id.as_str())
            .collect::<Vec<_>>(),
        vec!["alpha", "beta"]
    );
    assert_eq!(
        forward
            .sections
            .iter()
            .map(|section| section.id.as_str())
            .collect::<Vec<_>>(),
        reverse
            .sections
            .iter()
            .map(|section| section.id.as_str())
            .collect::<Vec<_>>()
    );
}

#[test]
fn priority_drop_tier_and_stable_id_drive_selection_not_render_order() {
    let candidates = vec![
        ContextCandidate::new(
            prompt_section("zeta", "selected by stable id"),
            None,
            policy(false, RetentionPriority::High, DropTier::Last, 10),
        ),
        ContextCandidate::new(
            prompt_section("alpha", "selected by drop tier"),
            None,
            policy(false, RetentionPriority::High, DropTier::Late, 30),
        ),
        ContextCandidate::new(
            prompt_section("beta", "omitted"),
            None,
            policy(false, RetentionPriority::High, DropTier::Late, 20),
        ),
    ];
    let budget =
        estimate_section_tokens(&candidates[0].full) + estimate_section_tokens(&candidates[1].full);

    let plan = plan_context(candidates, budget).unwrap();
    let included = plan
        .sections
        .iter()
        .map(|section| section.id.as_str())
        .collect::<Vec<_>>();

    assert_eq!(included, vec!["zeta", "alpha"]);
    assert_eq!(
        plan.evidence
            .decisions
            .iter()
            .find(|decision| decision.candidate_id == "beta")
            .unwrap()
            .outcome,
        ContextPlanOutcome::Omitted
    );
}

#[test]
fn records_full_compact_truncated_and_omitted_outcomes() {
    let full = ContextCandidate::new(
        prompt_section("full", "fits"),
        None,
        policy(false, RetentionPriority::Critical, DropTier::Last, 0),
    );
    let compact = ContextCandidate::new(
        prompt_section("compact", &"large ".repeat(80)),
        Some(prompt_section("compact", "small")),
        policy(false, RetentionPriority::High, DropTier::Last, 1),
    );
    let truncated = ContextCandidate::new(
        prompt_section("truncated", &"truncate ".repeat(80)),
        None,
        policy(false, RetentionPriority::Normal, DropTier::Normal, 2),
    );
    let omitted = ContextCandidate::new(
        prompt_section("omitted", "cannot fit"),
        None,
        policy(false, RetentionPriority::Low, DropTier::Early, 3),
    );
    let budget = estimate_section_tokens(&full.full)
        + estimate_section_tokens(compact.compact.as_ref().unwrap())
        + 24;

    let plan = plan_context(vec![omitted, truncated, compact, full], budget).unwrap();
    let outcomes = plan
        .evidence
        .decisions
        .iter()
        .map(|decision| (decision.candidate_id.as_str(), decision.outcome))
        .collect::<BTreeMap<_, _>>();

    assert_eq!(outcomes["full"], ContextPlanOutcome::Full);
    assert_eq!(outcomes["compact"], ContextPlanOutcome::Compact);
    assert_eq!(outcomes["truncated"], ContextPlanOutcome::Truncated);
    assert_eq!(outcomes["omitted"], ContextPlanOutcome::Omitted);
    assert_eq!(
        plan.evidence
            .decisions
            .iter()
            .find(|decision| decision.candidate_id == "omitted")
            .unwrap()
            .reason,
        ContextPlanReason::OmittedDropTier
    );
}

#[test]
fn reprojection_updates_recent_turn_allocation_evidence() {
    let candidate = ContextCandidate::new(
        prompt_section("recent_turns", &"turn ".repeat(80)),
        None,
        policy(false, RetentionPriority::High, DropTier::Late, 0),
    );
    let full_budget = estimate_section_tokens(&candidate.full);
    let mut plan = plan_context(vec![candidate], full_budget).unwrap();
    let replacement = prompt_section("recent_turns", "one compact projected turn");

    plan.evidence
        .record_reprojection("recent_turns", Some(&replacement));

    let decision = &plan.evidence.decisions[0];
    assert_eq!(decision.outcome, ContextPlanOutcome::Truncated);
    assert_eq!(
        decision.reason,
        ContextPlanReason::TruncatedToRemainingBudget
    );
    assert_eq!(
        decision.allocated_estimated_tokens,
        estimate_section_tokens(&replacement)
    );
    assert_eq!(
        plan.evidence.allocated_estimated_tokens,
        decision.allocated_estimated_tokens
    );
}

#[test]
fn compact_fallback_is_invoked_only_when_full_exceeds_remaining_budget() {
    let candidate = ContextCandidate::new(
        prompt_section("recent_turns", &"turn history entry ".repeat(120)),
        None,
        policy(false, RetentionPriority::High, DropTier::Late, 10),
    );
    let full_budget = estimate_section_tokens(&candidate.full);

    let mut calls = 0usize;
    let full_plan =
        plan_context_with_compact_fallback(vec![candidate.clone()], full_budget, |_| {
            calls += 1;
            Some(prompt_section("recent_turns", "compact recent turns"))
        })
        .unwrap();
    assert_eq!(calls, 0, "full fit must not render compact candidate");
    assert_eq!(
        full_plan.evidence.decisions[0].outcome,
        ContextPlanOutcome::Full
    );

    let compact_section = prompt_section("recent_turns", "compact recent turns");
    let compact_budget = estimate_section_tokens(&compact_section);
    assert!(compact_budget < full_budget);
    let compact_plan =
        plan_context_with_compact_fallback(vec![candidate], compact_budget, |candidate_id| {
            assert_eq!(candidate_id, "recent_turns");
            calls += 1;
            Some(compact_section.clone())
        })
        .unwrap();
    assert_eq!(calls, 1, "tight budget must render compact candidate once");
    assert_eq!(
        compact_plan.evidence.decisions[0].outcome,
        ContextPlanOutcome::Compact
    );
    assert_eq!(
        compact_plan.evidence.decisions[0].reason,
        ContextPlanReason::SelectedCompactForBudget
    );
    assert_eq!(compact_plan.sections[0].content, "compact recent turns");
}

#[test]
fn budget_fallback_receives_remaining_budget_and_records_truncated_compact_and_omitted() {
    let candidate = ContextCandidate::new(
        prompt_section("recent_turns", &"turn history entry ".repeat(120)),
        None,
        policy(false, RetentionPriority::High, DropTier::Late, 10),
    );
    let full_budget = estimate_section_tokens(&candidate.full);

    // 1. Full fit must not invoke budget_fallback.
    let mut calls = 0usize;
    let full_plan =
        plan_context_with_budget_fallback(vec![candidate.clone()], full_budget, |_, _| {
            calls += 1;
            Some(ContextBudgetFallback::Compact(prompt_section(
                "recent_turns",
                "compact",
            )))
        })
        .unwrap();
    assert_eq!(calls, 0);
    assert_eq!(
        full_plan.evidence.decisions[0].outcome,
        ContextPlanOutcome::Full
    );
    assert_eq!(
        full_plan.evidence.decisions[0].reason,
        ContextPlanReason::SelectedFull
    );

    // 2. Intermediate budget passes exact remaining_budget and selects Truncated.
    let truncated_section = prompt_section("recent_turns", &"recent complete turn ".repeat(20));
    let truncated_tokens = estimate_section_tokens(&truncated_section);
    let intermediate_budget = truncated_tokens + 15;
    assert!(intermediate_budget < full_budget);
    let mut observed_budget = None;
    let truncated_plan = plan_context_with_budget_fallback(
        vec![candidate.clone()],
        intermediate_budget,
        |candidate_id, remaining_budget| {
            assert_eq!(candidate_id, "recent_turns");
            observed_budget = Some(remaining_budget);
            Some(ContextBudgetFallback::Truncated(truncated_section.clone()))
        },
    )
    .unwrap();
    assert_eq!(observed_budget, Some(intermediate_budget));
    assert_eq!(
        truncated_plan.evidence.decisions[0].outcome,
        ContextPlanOutcome::Truncated
    );
    assert_eq!(
        truncated_plan.evidence.decisions[0].reason,
        ContextPlanReason::TruncatedToRemainingBudget
    );
    assert_eq!(
        truncated_plan.evidence.decisions[0].allocated_estimated_tokens,
        truncated_tokens
    );
    assert_eq!(
        truncated_plan.sections[0].content,
        truncated_section.content
    );

    // 3. Compact floor fallback selects Compact / SelectedCompactForBudget.
    let compact_section = prompt_section("recent_turns", "compact floor");
    let compact_tokens = estimate_section_tokens(&compact_section);
    let compact_plan = plan_context_with_budget_fallback(
        vec![candidate.clone()],
        compact_tokens,
        |candidate_id, remaining_budget| {
            assert_eq!(candidate_id, "recent_turns");
            assert_eq!(remaining_budget, compact_tokens);
            Some(ContextBudgetFallback::Compact(compact_section.clone()))
        },
    )
    .unwrap();
    assert_eq!(
        compact_plan.evidence.decisions[0].outcome,
        ContextPlanOutcome::Compact
    );
    assert_eq!(
        compact_plan.evidence.decisions[0].reason,
        ContextPlanReason::SelectedCompactForBudget
    );
    assert_eq!(
        compact_plan.evidence.decisions[0].minimum_estimated_tokens,
        compact_tokens
    );
    assert_eq!(
        compact_plan.evidence.decisions[0].allocated_estimated_tokens,
        compact_tokens
    );

    // 4. Over-budget Compact, over-budget Truncated, and Omit all record Omitted without raw truncation.
    let too_tight = compact_tokens.saturating_sub(1);
    for fallback in [
        ContextBudgetFallback::Compact(compact_section.clone()),
        ContextBudgetFallback::Truncated(truncated_section.clone()),
        ContextBudgetFallback::Omit,
    ] {
        let omitted_plan =
            plan_context_with_budget_fallback(vec![candidate.clone()], too_tight, |_, _| {
                Some(fallback.clone())
            })
            .unwrap();
        assert!(omitted_plan.sections.is_empty());
        assert_eq!(
            omitted_plan.evidence.decisions[0].outcome,
            ContextPlanOutcome::Omitted
        );
        assert_eq!(
            omitted_plan.evidence.decisions[0].reason,
            ContextPlanReason::OmittedLowerPriority
        );
        assert_eq!(
            omitted_plan.evidence.decisions[0].allocated_estimated_tokens,
            0
        );
    }

    // 5. Static candidate.compact takes priority and never invokes budget_fallback.
    let static_compact = prompt_section("recent_turns", "static compact");
    let static_tokens = estimate_section_tokens(&static_compact);
    let static_candidate = ContextCandidate::new(
        candidate.full.clone(),
        Some(static_compact.clone()),
        candidate.policy,
    );
    let mut static_calls = 0usize;
    let static_plan = plan_context_with_budget_fallback(
        vec![static_candidate.clone()],
        static_tokens + 20,
        |_, _| {
            static_calls += 1;
            Some(ContextBudgetFallback::Truncated(truncated_section.clone()))
        },
    )
    .unwrap();
    assert_eq!(static_calls, 0);
    assert_eq!(
        static_plan.evidence.decisions[0].outcome,
        ContextPlanOutcome::Compact
    );
    assert_eq!(
        static_plan.evidence.decisions[0].reason,
        ContextPlanReason::SelectedCompactForBudget
    );
    assert_eq!(static_plan.sections[0].content, "static compact");

    let static_omitted = plan_context_with_budget_fallback(
        vec![static_candidate],
        static_tokens.saturating_sub(1),
        |_, _| {
            static_calls += 1;
            Some(ContextBudgetFallback::Truncated(compact_section.clone()))
        },
    )
    .unwrap();
    assert_eq!(static_calls, 0);
    assert_eq!(
        static_omitted.evidence.decisions[0].outcome,
        ContextPlanOutcome::Omitted
    );

    // 6. Replacement ID mismatch fails closed for both Truncated and Compact.
    for bad_fallback in [
        ContextBudgetFallback::Truncated(prompt_section("wrong_id", "bad")),
        ContextBudgetFallback::Compact(prompt_section("wrong_id", "bad")),
    ] {
        let err = plan_context_with_budget_fallback(
            vec![candidate.clone()],
            intermediate_budget,
            |_, _| Some(bad_fallback.clone()),
        )
        .unwrap_err();
        assert_eq!(
            err,
            ContextPlanningError::CompactCandidateIdMismatch {
                candidate_id: "recent_turns".to_string(),
            }
        );
    }
}
