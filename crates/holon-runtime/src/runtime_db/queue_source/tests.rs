use super::*;

#[test]
fn optional_link_loss_distinguishes_allocated_turn_from_pruned_history() {
    let mut links = SelectedSourceLinks {
        task: None,
        work: None,
        turn: Some(LinkedTarget::Missing),
    };
    assert_eq!(links.optional_link_loss(), None);
    links.work = Some(LinkedTarget::Missing);
    assert_eq!(
        links.optional_link_loss(),
        Some(QueueDispositionReason::LinkedTargetMissing)
    );
    links.turn = Some(LinkedTarget::Pruned(7));
    assert_eq!(
        links.optional_link_loss(),
        Some(QueueDispositionReason::LinkedHistoryPruned)
    );
}

#[test]
fn ordinary_admission_requires_a_transport_contract_not_a_claim_in_the_body() {
    let mut message = MessageEnvelope::new(
        "agent",
        MessageKind::WebhookEvent,
        MessageOrigin::Webhook {
            source: "fixture".into(),
            event_type: None,
        },
        AuthorityClass::IntegrationSignal,
        Priority::Normal,
        MessageBody::Text {
            text: "fixture".into(),
        },
    )
    .with_admission(
        MessageDeliverySurface::HttpWebhook,
        AdmissionContext::PublicUnauthenticated,
    );
    message.message_seq = Some(1);
    assert!(independent_plain_admission(&message));
    let mut mismatch = message.clone();
    mismatch.authority_class = AuthorityClass::OperatorInstruction;
    assert!(!independent_plain_admission(&mismatch));
    let mut empty = message.clone();
    empty.body = MessageBody::Json {
        value: serde_json::Value::Null,
    };
    assert!(!independent_plain_admission(&empty));
    let mut interjection = message.clone();
    interjection.priority = Priority::Interject;
    assert!(!independent_plain_admission(&interjection));

    message.kind = MessageKind::CallbackEvent;
    message.origin = MessageOrigin::Callback {
        descriptor_id: "fixture".into(),
        source: None,
    };
    message.delivery_surface = Some(MessageDeliverySurface::HttpCallbackWake);
    message.admission_context = Some(AdmissionContext::ExternalTriggerCapability);
    assert!(!independent_plain_admission(&message));

    message.kind = MessageKind::OperatorPrompt;
    message.origin = MessageOrigin::Operator {
        actor_id: None,
        actor_display_name: None,
    };
    message.delivery_surface = Some(MessageDeliverySurface::HttpControlPrompt);
    message.admission_context = Some(AdmissionContext::ControlAuthenticated);
    message.authority_class = AuthorityClass::ExternalEvidence;
    assert!(independent_plain_admission(&message));
    message.admission_context = Some(AdmissionContext::PublicUnauthenticated);
    assert!(!independent_plain_admission(&message));
}
