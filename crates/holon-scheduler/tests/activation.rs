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
fn operator_interjection_detected() {
    let msg = MessageEnvelope::new(
        "agent-1",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: Some("user".into()),
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Interject,
        MessageBody::Text {
            text: "urgent".into(),
        },
    )
    .with_admission(
        MessageDeliverySurface::RuntimeSystem,
        AdmissionContext::RuntimeOwned,
    );
    assert!(is_operator_interjection_message(&msg));
}

#[test]
fn non_interjection_priority_rejected() {
    let msg = MessageEnvelope::new(
        "agent-1",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: Some("user".into()),
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Next,
        MessageBody::Text {
            text: "normal".into(),
        },
    )
    .with_admission(
        MessageDeliverySurface::RuntimeSystem,
        AdmissionContext::RuntimeOwned,
    );
    assert!(!is_operator_interjection_message(&msg));
}

#[test]
fn non_operator_kind_rejected() {
    let msg = MessageEnvelope::new(
        "agent-1",
        MessageKind::SystemTick,
        MessageOrigin::Operator {
            actor_id: Some("user".into()),
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Interject,
        MessageBody::Text {
            text: "tick".into(),
        },
    )
    .with_admission(
        MessageDeliverySurface::RuntimeSystem,
        AdmissionContext::RuntimeOwned,
    );
    assert!(!is_operator_interjection_message(&msg));
}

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

#[test]
fn runtime_owned_unbound_child_followup_is_lifecycle_nudge() {
    let message = MessageEnvelope::new(
        "child",
        MessageKind::InternalFollowup,
        MessageOrigin::Task {
            task_id: "task-parent".into(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "delegated objective".into(),
        },
    )
    .with_admission(
        MessageDeliverySurface::RuntimeSystem,
        AdmissionContext::RuntimeOwned,
    );

    assert_eq!(
        canonical_activation_candidate(&message, None).unwrap(),
        Some(CanonicalActivationCandidate::LifecycleExternalNudge {
            agent_id: "child".into(),
        })
    );
}

#[test]
fn trusted_bound_provider_recovery_has_a_dedicated_candidate() {
    let mut message = MessageEnvelope::new(
        "default",
        MessageKind::InternalFollowup,
        MessageOrigin::System {
            subsystem: "model_lineage_recovery".into(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Next,
        MessageBody::Text {
            text: "continue provider recovery".into(),
        },
    )
    .with_admission(
        MessageDeliverySurface::RuntimeSystem,
        AdmissionContext::RuntimeOwned,
    );
    message.work_item_id = Some("work-provider-recovery".into());
    message.metadata = Some(serde_json::json!({
        "provider_recovery": {
            "fallback_model_ref": "anthropic/claude-sonnet-4-6",
            "source_turn_id": "turn-provider-failure",
            "source_message_id": "message-provider-failure",
            "source_terminal_kind": "deferred_to_fallback",
            "source_round": 1
        }
    }));

    assert_eq!(
        canonical_activation_candidate(&message, None).unwrap(),
        Some(CanonicalActivationCandidate::ProviderRecovery {
            work_item_id: "work-provider-recovery".into(),
        })
    );
}

#[test]
fn malformed_bound_provider_recovery_keeps_its_dedicated_candidate() {
    let mut message = MessageEnvelope::new(
        "default",
        MessageKind::InternalFollowup,
        MessageOrigin::System {
            subsystem: "model_lineage_recovery".into(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Next,
        MessageBody::Text {
            text: "missing provider recovery directive".into(),
        },
    )
    .with_admission(
        MessageDeliverySurface::RuntimeSystem,
        AdmissionContext::RuntimeOwned,
    );
    message.work_item_id = Some("work-malformed-recovery".into());

    assert_eq!(
        canonical_activation_candidate(&message, None).unwrap(),
        Some(CanonicalActivationCandidate::ProviderRecovery {
            work_item_id: "work-malformed-recovery".into(),
        })
    );
}

#[test]
fn runtime_owned_unbound_system_followup_is_lifecycle_nudge() {
    let message = MessageEnvelope::new(
        "default",
        MessageKind::InternalFollowup,
        MessageOrigin::System {
            subsystem: "first_run_intro".into(),
        },
        AuthorityClass::ExternalEvidence,
        Priority::Next,
        MessageBody::Text {
            text: "introduce the runtime".into(),
        },
    )
    .with_admission(
        MessageDeliverySurface::RuntimeSystem,
        AdmissionContext::RuntimeOwned,
    );

    assert_eq!(
        canonical_activation_candidate(&message, None).unwrap(),
        Some(CanonicalActivationCandidate::LifecycleExternalNudge {
            agent_id: "default".into(),
        })
    );
}

#[test]
fn runtime_owned_unbound_child_evidence_is_lifecycle_nudge() {
    let message = MessageEnvelope::new(
        "child",
        MessageKind::InternalFollowup,
        MessageOrigin::Task {
            task_id: "task-parent".into(),
        },
        AuthorityClass::ExternalEvidence,
        Priority::Normal,
        MessageBody::Text {
            text: "delegated evidence".into(),
        },
    )
    .with_admission(
        MessageDeliverySurface::RuntimeSystem,
        AdmissionContext::RuntimeOwned,
    );

    assert_eq!(
        canonical_activation_candidate(&message, None).unwrap(),
        Some(CanonicalActivationCandidate::LifecycleExternalNudge {
            agent_id: "child".into(),
        })
    );
}

#[test]
fn untrusted_unbound_internal_followup_is_not_a_canonical_candidate() {
    let message = MessageEnvelope::new(
        "child",
        MessageKind::InternalFollowup,
        MessageOrigin::Task {
            task_id: "task-parent".into(),
        },
        AuthorityClass::ExternalEvidence,
        Priority::Normal,
        MessageBody::Text {
            text: "untrusted followup".into(),
        },
    );

    assert_eq!(
        canonical_activation_candidate(&message, None).unwrap(),
        None
    );
}

#[test]
fn authenticated_operator_ingress_can_activate_low_authority_prompt_without_upgrade() {
    let mut message = MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: Some("holon_run".into()),
            actor_display_name: None,
        },
        AuthorityClass::IntegrationSignal,
        Priority::Normal,
        MessageBody::Text {
            text: "run controlled prompt".into(),
        },
    )
    .with_admission(
        MessageDeliverySurface::RunOnce,
        AdmissionContext::LocalProcess,
    );
    message.message_seq = Some(1);

    assert!(authenticated_operator_ingress(&message));
    let candidate = canonical_activation_candidate(&message, None)
        .unwrap()
        .expect("authenticated low-authority operator input should be activatable");
    assert_eq!(
        candidate,
        CanonicalActivationCandidate::ExactWaitResume {
            expected_work_item_id: None,
            correlated_wait: None,
        }
    );
    assert_eq!(message.authority_class, AuthorityClass::IntegrationSignal);

    message.message_seq = None;
    assert!(!authenticated_operator_ingress(&message));
    assert_eq!(
        canonical_activation_candidate(&message, None).unwrap(),
        None
    );
}

#[test]
fn trusted_high_authority_operator_prompt_keeps_legacy_activation_path() {
    let message = MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "legacy trusted prompt".into(),
        },
    );

    assert_eq!(
        canonical_activation_candidate(&message, None).unwrap(),
        Some(CanonicalActivationCandidate::ExactWaitResume {
            expected_work_item_id: None,
            correlated_wait: None,
        })
    );
}

#[test]
fn explicitly_bound_low_authority_operator_input_preserves_content_trust() {
    let mut message = MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: Some("holon_run".into()),
            actor_display_name: None,
        },
        AuthorityClass::ExternalEvidence,
        Priority::Normal,
        MessageBody::Text {
            text: "run external evidence".into(),
        },
    )
    .with_admission(
        MessageDeliverySurface::CliPrompt,
        AdmissionContext::LocalProcess,
    );
    message.message_seq = Some(1);
    message.work_item_id = Some("wi-operator".into());

    assert!(authenticated_operator_ingress(&message));
    let candidate = canonical_activation_candidate(&message, None)
        .unwrap()
        .expect("bound low-authority operator input should be activatable");
    assert!(matches!(
        candidate,
        CanonicalActivationCandidate::ExplicitlyBoundOperatorInput {
            work_item_id
        } if work_item_id == "wi-operator"
    ));
    assert_eq!(message.authority_class, AuthorityClass::ExternalEvidence);
}

#[test]
fn operator_interjection_classifier_requires_trusted_operator_interjection_prompt() {
    let trusted_interjection = MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Interject,
        MessageBody::Text {
            text: "interject".into(),
        },
    );
    assert!(is_operator_interjection_message(&trusted_interjection));

    let normal_operator = MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "normal".into(),
        },
    );
    assert!(!is_operator_interjection_message(&normal_operator));

    let webhook_interjection = MessageEnvelope::new(
        "default",
        MessageKind::WebhookEvent,
        MessageOrigin::Webhook {
            source: "test".into(),
            event_type: None,
        },
        AuthorityClass::IntegrationSignal,
        Priority::Interject,
        MessageBody::Text {
            text: "webhook".into(),
        },
    );
    assert!(!is_operator_interjection_message(&webhook_interjection));
}
