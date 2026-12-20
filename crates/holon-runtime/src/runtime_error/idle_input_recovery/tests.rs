use super::*;
use crate::runtime_error::{describe_runtime_error, RuntimeErrorDomain};

#[test]
fn idle_recovery_descriptor_is_typed_bounded_and_does_not_copy_error_context() {
    let sentinel = "sentinel-secret?token=credential";
    let error = anyhow::Error::new(
        IdleInputRecoveryRejection::new(
            IdleInputRecoveryPredicate::ActivationMismatch,
            "batch.activation_id",
        )
        .with_id("activation_id", Some("act_abc123"))
        .with_id("batch_activation_id", Some(sentinel)),
    )
    .context(sentinel);
    let descriptor = describe_runtime_error(&error);
    assert_eq!(descriptor.domain, RuntimeErrorDomain::Validation);
    assert_eq!(descriptor.code, "idle_input_recovery_activation_mismatch");
    assert!(!descriptor.retryable);
    assert_eq!(descriptor.safe_context["field"], "batch.activation_id");
    assert_eq!(descriptor.safe_context["activation_id"], "act_abc123");
    assert_eq!(
        descriptor.safe_context["batch_activation_id"],
        "redacted_invalid_id"
    );
    assert!(descriptor.source_chain.is_empty());
    assert!(!serde_json::to_string(&descriptor)
        .unwrap()
        .contains(sentinel));
    assert_eq!(
        safe_recovery_id(&format!("turn_{}", "a".repeat(65))),
        "redacted_invalid_id"
    );
    assert_eq!(safe_recovery_id("turn_a\nsecret"), "redacted_invalid_id");
    for id in [
        "activation:message:msg_ab12",
        "activation:message:msg_ab12:attempt:2",
    ] {
        assert_eq!(safe_recovery_id(id), id);
    }
    for id in [
        "activation:message:msg_ab12:attempt:0",
        "activation:message:msg_ab12:attempt:2?token=secret",
    ] {
        assert_eq!(safe_recovery_id(id), "redacted_invalid_id");
    }
}
