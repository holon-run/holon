use chrono::Utc;
use holon_domain::{
    AdmissionContext, AuthorityClass, MessageBody, MessageDeliverySurface, MessageEnvelope,
    MessageKind, MessageOrigin, Priority, TaskKind, TaskRecord, TaskStatus,
};
use holon_scheduler::activation::{
    authenticated_operator_ingress, canonical_activation_candidate,
    is_operator_interjection_message, CanonicalActivationCandidate,
};

#[test]
fn legacy_blocked_recheck_tick_has_no_activation_candidate() {
    let mut message = MessageEnvelope::new(
        "default",
        MessageKind::SystemTick,
        MessageOrigin::System {
            subsystem: "work_item_recheck".into(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Background,
        MessageBody::Text {
            text: "recheck".into(),
        },
    );
    message.work_item_id = Some("wi-target".into());
    message.metadata = Some(serde_json::json!({
        "work_item_recheck": {
            "count": 1,
            "primary_work_item_id": "wi-target",
            "primary_work_item_revision": 7_u64,
            "items": [{"work_item_id": "wi-target", "work_item_revision": 7_u64}]
        }
    }));
    assert_eq!(
        canonical_activation_candidate(&message, None).unwrap(),
        None
    );
    message.metadata = None;
    assert_eq!(
        canonical_activation_candidate(&message, None).unwrap(),
        None
    );
}

// --- is_operator_interjection_message ---
#[test]
fn unbound_terminal_task_result_is_lifecycle_nudge_without_a_wait() {
    let mut message = MessageEnvelope::new(
        "default",
        MessageKind::TaskResult,
        MessageOrigin::Task {
            task_id: "task-terminal".into(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Next,
        MessageBody::Text {
            text: "terminal result".into(),
        },
    );
    message.task_id = Some("task-terminal".into());
    let task = TaskRecord {
        id: "task-terminal".into(),
        agent_id: "default".into(),
        kind: TaskKind::CommandTask,
        status: TaskStatus::Completed,
        created_at: Utc::now(),
        updated_at: Utc::now(),
        parent_message_id: None,
        work_item_id: None,
        summary: Some("terminal task".into()),
        detail: Some(serde_json::json!({
            "terminal_reentry": true,
        })),
        recovery: None,
    };

    assert_eq!(
        canonical_activation_candidate(&message, Some(&task)).unwrap(),
        Some(CanonicalActivationCandidate::LifecycleExternalNudge {
            agent_id: "default".into(),
        })
    );
}

// --- is_operator_interjection_message: each row breaks exactly one guard field ---

#[test]
fn is_operator_interjection_message_rejects_when_a_single_guard_field_differs() {
    fn message(
        kind: MessageKind,
        origin: MessageOrigin,
        authority: AuthorityClass,
        priority: Priority,
    ) -> MessageEnvelope {
        MessageEnvelope::new(
            "agent-1",
            kind,
            origin,
            authority,
            priority,
            MessageBody::Text {
                text: "prompt".into(),
            },
        )
    }
    let operator = MessageOrigin::Operator {
        actor_id: Some("user".into()),
        actor_display_name: None,
    };
    let op = AuthorityClass::OperatorInstruction;
    let inject = Priority::Interject;
    #[rustfmt::skip]
    let cases = [
        ("trusted_interjection", true, MessageKind::OperatorPrompt, operator.clone(), op.clone(), inject.clone()),
        ("non_interjection_priority", false, MessageKind::OperatorPrompt, operator.clone(), op.clone(), Priority::Next),
        ("non_operator_kind", false, MessageKind::SystemTick, operator.clone(), op.clone(), inject.clone()),
        ("non_operator_origin", false, MessageKind::OperatorPrompt, webhook_origin(), op.clone(), inject.clone()),
        ("non_operator_authority", false, MessageKind::OperatorPrompt, operator, AuthorityClass::IntegrationSignal, inject),
    ];
    for (case, expected, kind, origin, authority, priority) in cases {
        let message = message(kind, origin, authority, priority);
        assert_eq!(
            is_operator_interjection_message(&message),
            expected,
            "case={case}"
        );
    }
}

// --- InternalFollowup: runtime-owned unbound followups nudge the lifecycle;
// --- bound provider recovery keeps its candidate even without a directive.

fn webhook_origin() -> MessageOrigin {
    MessageOrigin::Webhook {
        source: "test".into(),
        event_type: None,
    }
}

fn intro_origin() -> MessageOrigin {
    MessageOrigin::System {
        subsystem: "first_run_intro".into(),
    }
}

#[test]
fn internal_followup_activation_matches_binding_and_provenance_contract() {
    fn followup(
        agent_id: &str,
        origin: MessageOrigin,
        authority: AuthorityClass,
        admitted: bool,
    ) -> MessageEnvelope {
        let message = MessageEnvelope::new(
            agent_id,
            MessageKind::InternalFollowup,
            origin,
            authority,
            Priority::Normal,
            MessageBody::Text {
                text: "followup".into(),
            },
        );
        if admitted {
            message.with_admission(
                MessageDeliverySurface::RuntimeSystem,
                AdmissionContext::RuntimeOwned,
            )
        } else {
            message
        }
    }
    fn bound(mut message: MessageEnvelope, work_item_id: &str, directive: bool) -> MessageEnvelope {
        message.work_item_id = Some(work_item_id.into());
        if directive {
            message.metadata = Some(serde_json::json!({
                "provider_recovery": {
                    "fallback_model_ref": "anthropic/claude-sonnet-4-6",
                    "source_turn_id": "turn-provider-failure",
                    "source_message_id": "message-provider-failure",
                    "source_terminal_kind": "deferred_to_fallback",
                    "source_round": 1
                }
            }));
        }
        message
    }
    let task_parent = MessageOrigin::Task {
        task_id: "task-parent".into(),
    };
    let recovery_subsystem = MessageOrigin::System {
        subsystem: "model_lineage_recovery".into(),
    };
    let rt = AuthorityClass::RuntimeInstruction;
    let untrusted = AuthorityClass::ExternalEvidence;
    #[rustfmt::skip]
    let cases = [
        ("runtime_owned_unbound_child_followup", followup("child", task_parent.clone(), rt.clone(), true), FollowupExpectation::LifecycleNudge),
        ("trusted_bound_provider_recovery", bound(followup("default", recovery_subsystem.clone(), rt.clone(), true), "work-provider-recovery", true), FollowupExpectation::ProviderRecovery),
        ("malformed_bound_provider_recovery", bound(followup("default", recovery_subsystem, rt, true), "work-malformed-recovery", false), FollowupExpectation::ProviderRecovery),
        ("runtime_owned_unbound_system_followup", followup("default", intro_origin(), untrusted.clone(), true), FollowupExpectation::LifecycleNudge),
        ("runtime_owned_unbound_child_evidence", followup("child", task_parent.clone(), untrusted.clone(), true), FollowupExpectation::LifecycleNudge),
        ("untrusted_unbound_internal_followup", followup("child", task_parent, untrusted, false), FollowupExpectation::None),
    ];
    for (case, message, expected) in cases {
        let candidate = canonical_activation_candidate(&message, None).unwrap();
        if let Some(CanonicalActivationCandidate::ProviderRecovery { ref work_item_id }) = candidate
        {
            assert_eq!(
                message.work_item_id.as_deref(),
                Some(work_item_id.as_str()),
                "case={case}"
            );
        }
        assert_eq!(classify(candidate), expected, "case={case}");
    }
}

#[derive(Debug, PartialEq)]
enum FollowupExpectation {
    LifecycleNudge,
    ProviderRecovery,
    None,
}

fn classify(candidate: Option<CanonicalActivationCandidate>) -> FollowupExpectation {
    match candidate {
        Some(CanonicalActivationCandidate::LifecycleExternalNudge { .. }) => {
            FollowupExpectation::LifecycleNudge
        }
        Some(CanonicalActivationCandidate::ProviderRecovery { .. }) => {
            FollowupExpectation::ProviderRecovery
        }
        _ => FollowupExpectation::None,
    }
}

// --- OperatorPrompt: each row pins one activation path or one rejection gate ---

#[test]
fn operator_prompt_activation_follows_binding_trust_and_sequencing_contract() {
    fn prompt(
        authority: AuthorityClass,
        surface: Option<MessageDeliverySurface>,
        sequenced: bool,
    ) -> MessageEnvelope {
        let mut message = MessageEnvelope::new(
            "default",
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: Some("holon_run".into()),
                actor_display_name: None,
            },
            authority,
            Priority::Normal,
            MessageBody::Text {
                text: "operator prompt".into(),
            },
        );
        if let Some(surface) = surface {
            message = message.with_admission(surface, AdmissionContext::LocalProcess);
        }
        message.message_seq = sequenced.then_some(1);
        message
    }
    let runonce = Some(MessageDeliverySurface::RunOnce);
    let cli = Some(MessageDeliverySurface::CliPrompt);
    #[rustfmt::skip]
    let cases = [
        ("authenticated_unbound_low_authority", AuthorityClass::IntegrationSignal, runonce, true, None, OperatorExpectation::ExactWaitResume),
        ("unsequenced_low_authority_rejected", AuthorityClass::IntegrationSignal, runonce, false, None, OperatorExpectation::None),
        ("legacy_high_authority_unbound", AuthorityClass::OperatorInstruction, None, false, None, OperatorExpectation::ExactWaitResume),
        ("authenticated_bound_low_authority", AuthorityClass::ExternalEvidence, cli, true, Some("wi-operator"), OperatorExpectation::ExplicitlyBound),
    ];
    for (case, authority, surface, sequenced, work_item_id, expected) in cases {
        let mut message = prompt(authority, surface, sequenced);
        message.work_item_id = work_item_id.map(Into::into);
        if surface.is_some() {
            assert_eq!(
                authenticated_operator_ingress(&message),
                sequenced,
                "case={case}"
            );
        }
        let candidate = canonical_activation_candidate(&message, None).unwrap();
        if let Some(CanonicalActivationCandidate::ExplicitlyBoundOperatorInput {
            ref work_item_id,
        }) = candidate
        {
            assert_eq!(
                Some(work_item_id.as_str()),
                message.work_item_id.as_deref(),
                "case={case}"
            );
        }
        assert_eq!(classify_operator(candidate), expected, "case={case}");
        assert_eq!(message.authority_class, authority, "case={case}");
    }
}

#[derive(Debug, PartialEq)]
enum OperatorExpectation {
    ExactWaitResume,
    ExplicitlyBound,
    None,
}

fn classify_operator(candidate: Option<CanonicalActivationCandidate>) -> OperatorExpectation {
    match candidate {
        Some(CanonicalActivationCandidate::ExactWaitResume {
            expected_work_item_id: None,
            correlated_wait: None,
        }) => OperatorExpectation::ExactWaitResume,
        Some(CanonicalActivationCandidate::ExplicitlyBoundOperatorInput { .. }) => {
            OperatorExpectation::ExplicitlyBound
        }
        _ => OperatorExpectation::None,
    }
}
