use super::*;
use crate::runtime_db::PersistenceFailurePhase;

#[test]
fn oauth_refresh_brief_preserves_safe_reason_and_active_model_with_or_without_source() {
    use crate::provider::{
        provider_transport_error_with_code, provider_turn_error, ProviderFailureClassification,
        ProviderFailureKind, ProviderTransportDiagnostics, RetryDisposition,
    };

    let diagnostics: ProviderTransportDiagnostics = serde_json::from_value(serde_json::json!({
        "stage": "oauth_refresh",
        "provider": "xai",
        "status": 400,
        "source_chain": ["OAuth refresh rejected with HTTP 400 (refresh_failed)"]
    }))
    .unwrap();
    let timeline: crate::provider::ProviderAttemptTimeline =
        serde_json::from_value(serde_json::json!({
            "requested_model_ref": "openai@default/requested",
            "attempts": [{
                "provider": "xai",
                "model_ref": "xai@default/grok-test",
                "attempt": 1,
                "max_attempts": 3,
                "failure_kind": "auth_error",
                "disposition": "fail_fast",
                "outcome": "fail_fast_aborted",
                "advanced_to_fallback": false,
                "transport_diagnostics": diagnostics
            }]
        }))
        .unwrap();
    for with_source in [true, false] {
        let source = if with_source {
            provider_transport_error_with_code(
                ProviderFailureClassification {
                    kind: ProviderFailureKind::AuthError,
                    disposition: RetryDisposition::FailFast,
                },
                None,
                Some(400),
                Some(diagnostics.clone()),
                "OAuth refresh failed: private-upstream-payload",
            )
        } else {
            AnyhowError::msg("provider source no longer available")
        };
        let error = provider_turn_error("provider turn failed", timeline.clone(), source);
        let descriptor = describe_runtime_error(&error);
        assert_eq!(descriptor.domain, RuntimeErrorDomain::Provider);
        assert_eq!(descriptor.code, "auth_error");
        assert!(!descriptor.retryable);
        assert!(descriptor
            .operator_message
            .contains("xai@default/grok-test"));
        assert!(descriptor.operator_message.contains("refresh_failed"));
        assert!(descriptor.operator_message.contains("HTTP 400"));
        assert!(!descriptor
            .operator_message
            .contains("private-upstream-payload"));
        assert!(descriptor.recovery_hint.unwrap().contains("sign in again"));
    }
}

#[test]
fn oauth_refresh_transient_connection_failure_is_retryable_with_staged_hint() {
    use crate::provider::{
        provider_transport_error_with_code, ProviderFailureClassification, ProviderFailureKind,
        ProviderTransportDiagnostics, RetryDisposition,
    };

    let diagnostics: ProviderTransportDiagnostics = serde_json::from_value(serde_json::json!({
        "stage": "oauth_refresh",
        "provider": "xai",
        "source_chain": ["OAuth refresh failed: endpoint discovery failed (refresh_failed)"]
    }))
    .unwrap();
    let error = provider_transport_error_with_code(
        ProviderFailureClassification {
            kind: ProviderFailureKind::Connection,
            disposition: RetryDisposition::Retryable,
        },
        None,
        None,
        Some(diagnostics),
        "xai Holon credential profile operator-oauth: OAuth refresh failed",
    );
    let descriptor = describe_runtime_error(&error);
    assert_eq!(descriptor.domain, RuntimeErrorDomain::Provider);
    assert_eq!(descriptor.code, "connection");
    assert!(descriptor.retryable);
    let hint = descriptor.recovery_hint.unwrap();
    assert!(hint.contains("temporarily unavailable"));
    // Transient and rejected refresh failures carry different guidance.
    assert!(!hint.contains("sign in again"));

    // Away from the refresh stage the generic connection guidance applies.
    let plain = provider_transport_error_with_code(
        ProviderFailureClassification {
            kind: ProviderFailureKind::Connection,
            disposition: RetryDisposition::Retryable,
        },
        None,
        None,
        None,
        "connection failed",
    );
    let descriptor = describe_runtime_error(&plain);
    assert_eq!(
        descriptor.recovery_hint.as_deref(),
        Some("retry the provider request")
    );
}

#[test]
fn provider_operator_message_keeps_typed_code_and_budget_evidence() {
    use crate::provider::{
        provider_transport_error_with_code, set_provider_transport_details,
        ProviderFailureClassification, ProviderFailureKind, RetryDisposition,
    };

    let error = provider_transport_error_with_code(
        ProviderFailureClassification {
            kind: ProviderFailureKind::ContractError,
            disposition: RetryDisposition::FailFast,
        },
        Some("image_budget_exceeded"),
        None,
        None,
        "required markdown images exceed runtime attachment budget: private /home/x/secret.png",
    );
    let error = set_provider_transport_details(
        error,
        [
            ("image_count".to_string(), "12".to_string()),
            ("max_images".to_string(), "8".to_string()),
            ("decoded_bytes".to_string(), "268435456".to_string()),
            ("max_decoded_bytes".to_string(), "20971520".to_string()),
            ("private_payload".to_string(), "provider-secret".to_string()),
        ],
    );
    let descriptor = describe_runtime_error(&error);
    assert_eq!(descriptor.domain, RuntimeErrorDomain::Provider);
    assert_eq!(descriptor.code, "image_budget_exceeded");
    let message = &descriptor.operator_message;
    assert!(message.starts_with("provider request failed: contract_error"));
    assert!(message.contains("image_budget_exceeded"));
    assert!(message.contains("image_count=12"));
    assert!(message.contains("max_images=8"));
    assert!(message.contains("decoded_bytes=268435456"));
    assert!(message.contains("max_decoded_bytes=20971520"));
    assert!(message.contains("reduce or split current image attachments"));
    assert_eq!(
        descriptor.safe_context["cause_code"],
        "image_budget_exceeded"
    );
    assert_eq!(descriptor.safe_context["image_count"], "12");
    assert_eq!(descriptor.safe_context["max_images"], "8");
    // Only whitelisted evidence reaches presentation surfaces.
    assert!(!message.contains("private_payload"));
    assert!(!message.contains("secret"));
    let serialized = serde_json::to_string(&descriptor).unwrap();
    assert!(!serialized.contains("private_payload"));
    assert!(!serialized.contains("provider-secret"));
    assert!(!serialized.contains("/home/x/secret.png"));
}

#[test]
fn provider_operator_message_without_typed_code_stays_generic() {
    use crate::provider::{
        provider_transport_error_with_code, ProviderFailureClassification, ProviderFailureKind,
        RetryDisposition,
    };

    let error = provider_transport_error_with_code(
        ProviderFailureClassification {
            kind: ProviderFailureKind::Connection,
            disposition: RetryDisposition::Retryable,
        },
        None,
        None,
        None,
        "connection reset by peer",
    );
    let descriptor = describe_runtime_error(&error);
    assert_eq!(descriptor.code, "connection");
    assert_eq!(
        descriptor.operator_message,
        "provider request failed: connection"
    );
    assert!(!descriptor.safe_context.contains_key("cause_code"));
}

#[test]
fn provider_operator_message_skips_redundant_code_when_it_equals_kind() {
    use crate::provider::{
        provider_transport_error_with_code, ProviderFailureClassification, ProviderFailureKind,
        RetryDisposition,
    };

    let error = provider_transport_error_with_code(
        ProviderFailureClassification {
            kind: ProviderFailureKind::AuthError,
            disposition: RetryDisposition::FailFast,
        },
        Some("auth_error"),
        Some(401),
        None,
        "provider credentials rejected",
    );
    let descriptor = describe_runtime_error(&error);
    assert_eq!(descriptor.code, "auth_error");
    assert_eq!(
        descriptor.operator_message,
        "provider request failed: auth_error"
    );
    assert!(!descriptor.safe_context.contains_key("cause_code"));
    assert_eq!(descriptor.safe_context["status"], "401");
}

#[test]
fn context_resource_recovery_retries_conflicts_but_not_identity_or_closed_scopes() {
    use crate::runtime::resource_observation::{
        ResourceFreshness, ResourceObservationError as Error,
    };
    for error in [
        Error::SourceChanged,
        Error::ObsoleteRefresh,
        Error::InventorySnapshotChanged,
        Error::NotReady(ResourceFreshness::Dirty(
            crate::runtime::resource_observation::ResourceInvalidation::KnownWrite,
        )),
    ] {
        let error = AnyhowError::new(error).context("context acquisition");
        let descriptor = describe_runtime_error(&error);
        assert_eq!(descriptor.domain, RuntimeErrorDomain::Conflict);
        assert_eq!(descriptor.code, "context_resource_changed");
        assert!(descriptor.retryable);
    }
    for error in [
        Error::ScopeChanged,
        Error::NotReady(ResourceFreshness::Closed),
        Error::GenerationExhausted,
    ] {
        assert!(!describe_runtime_error(&AnyhowError::new(error)).retryable);
    }
    let writer = AnyhowError::new(crate::host::context_resources::ContextResourceWritersActive);
    assert!(describe_runtime_error(&writer).retryable);
}

#[test]
fn sqlite_lock_classification_requires_a_known_transaction_outcome() {
    use crate::runtime_db::persistence::mark_persistence_failure;
    fn locked() -> AnyhowError {
        AnyhowError::new(rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY_SNAPSHOT),
            Some("database is locked".into()),
        ))
    }
    let unknown = describe_runtime_error(&locked());
    assert_eq!(unknown.domain, RuntimeErrorDomain::Storage);
    assert_eq!(unknown.code, "runtime_db_locked");
    assert!(!unknown.retryable);
    assert_eq!(unknown.safe_context["sqlite_code"], "5");
    assert_eq!(unknown.safe_context["sqlite_extended_code"], "517");
    let rolled_back = mark_persistence_failure(
        locked(),
        PersistenceCertainty::DefinitelyNotCommitted,
        PersistenceFailurePhase::Callback,
        None,
    );
    let known = describe_runtime_error(&rolled_back);
    assert_eq!(known.code, "runtime_db_busy");
    assert!(known.retryable);
    let ambiguous = mark_persistence_failure(
        locked(),
        PersistenceCertainty::Indeterminate,
        PersistenceFailurePhase::Commit,
        None,
    );
    let unknown = describe_runtime_error(&ambiguous);
    assert_eq!(unknown.code, "runtime_db_outcome_unknown");
    assert!(!unknown.retryable);
    assert_eq!(unknown.safe_context["phase"], "commit");
    assert_eq!(unknown.safe_context["sqlite_extended_code"], "517");
}

#[test]
fn sqlite_error_with_read_context_preserves_safe_operation_and_phase() {
    use anyhow::Context;

    let error = AnyhowError::new(rusqlite::Error::SqliteFailure(
        rusqlite::ffi::Error {
            code: rusqlite::ErrorCode::Unknown,
            extended_code: 1,
        },
        Some("private SQL text /secret/runtime.db".into()),
    ))
    .context(holon_storage::RuntimeDbReadContext::new(
        "deletion_response.resource_counts",
        "read_after_submit",
    ));

    let descriptor = describe_runtime_error(&error);
    assert_eq!(descriptor.domain, RuntimeErrorDomain::Storage);
    assert_eq!(descriptor.code, "runtime_db_error");
    assert_eq!(
        descriptor.safe_context["operation"],
        "deletion_response.resource_counts"
    );
    assert_eq!(descriptor.safe_context["phase"], "read_after_submit");
    let serialized = serde_json::to_string(&descriptor).unwrap();
    assert!(!serialized.contains("/secret/runtime.db"));
}

#[test]
fn sqlite_full_is_retryable_only_after_confirmed_rollback() {
    use crate::runtime_db::persistence::mark_persistence_failure;

    fn full() -> AnyhowError {
        AnyhowError::new(rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error {
                code: rusqlite::ErrorCode::DiskFull,
                extended_code: 13,
            },
            Some("database or disk is full".into()),
        ))
    }

    let rolled_back = mark_persistence_failure(
        full(),
        PersistenceCertainty::DefinitelyNotCommitted,
        PersistenceFailurePhase::Callback,
        None,
    );
    let descriptor = describe_runtime_error(&rolled_back);
    assert_eq!(descriptor.domain, RuntimeErrorDomain::Storage);
    assert_eq!(descriptor.code, "runtime_db_full");
    assert!(descriptor.retryable);
    assert_eq!(descriptor.safe_context["sqlite_code"], "13");
    assert_eq!(descriptor.safe_context["sqlite_extended_code"], "13");
    assert_eq!(descriptor.safe_context["phase"], "callback");
    assert_eq!(
        descriptor.safe_context["persistence_certainty"],
        "definitely_not_committed"
    );
    assert!(holon_storage::connection::is_retryable_db_error(
        &rolled_back
    ));

    let indeterminate = mark_persistence_failure(
        full(),
        PersistenceCertainty::Indeterminate,
        PersistenceFailurePhase::Commit,
        None,
    );
    let descriptor = describe_runtime_error(&indeterminate);
    assert_eq!(descriptor.code, "runtime_db_outcome_unknown");
    assert!(!descriptor.retryable);
    assert_eq!(descriptor.safe_context["phase"], "commit");
    assert_eq!(
        descriptor.safe_context["persistence_certainty"],
        "indeterminate"
    );
    assert!(!holon_storage::connection::is_retryable_db_error(
        &indeterminate
    ));
}

#[test]
fn sqlite_full_does_not_expand_retry_policy_to_other_storage_errors() {
    use crate::runtime_db::persistence::mark_persistence_failure;

    for code in [
        rusqlite::ErrorCode::DiskFull,
        rusqlite::ErrorCode::SystemIoFailure,
        rusqlite::ErrorCode::ReadOnly,
        rusqlite::ErrorCode::DatabaseCorrupt,
        rusqlite::ErrorCode::OutOfMemory,
        rusqlite::ErrorCode::CannotOpen,
    ] {
        let error = AnyhowError::new(rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error {
                code,
                extended_code: code as i32,
            },
            None,
        ));
        let error = mark_persistence_failure(
            error,
            PersistenceCertainty::DefinitelyNotCommitted,
            PersistenceFailurePhase::Callback,
            None,
        );
        let descriptor = describe_runtime_error(&error);
        if code == rusqlite::ErrorCode::DiskFull {
            assert_eq!(descriptor.code, "runtime_db_full");
            assert!(descriptor.retryable);
        } else {
            assert_ne!(descriptor.code, "runtime_db_full");
            assert!(!holon_storage::connection::is_retryable_db_error(&error));
        }
    }
}
#[test]
fn storage_busy_and_locked_safe_context_carry_operation_phase_certainty() {
    use crate::runtime_db::persistence::mark_persistence_failure;

    // Retryable busy without persistence evidence: operation comes from
    // the retryable marker; phase defaults; certainty is the confirmed
    // rollback that justified the retryable classification.
    let busy = AnyhowError::new(RuntimeDbRetryableError::new(
        "task preparation commit",
        std::path::Path::new("runtime.sqlite"),
        "database is locked",
    ));
    let descriptor = describe_runtime_error(&busy);
    assert_eq!(descriptor.code, "runtime_db_busy");
    assert!(descriptor.retryable);
    assert_eq!(
        descriptor.safe_context["operation"],
        "task preparation commit"
    );
    assert_eq!(descriptor.safe_context["phase"], "unknown");
    assert_eq!(
        descriptor.safe_context["persistence_certainty"],
        "definitely_not_committed"
    );

    // Locked without a known transaction outcome: consistent keys with
    // an indeterminate certainty.
    let locked = AnyhowError::new(rusqlite::Error::SqliteFailure(
        rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY),
        Some("database is locked".into()),
    ));
    let descriptor = describe_runtime_error(&locked);
    assert_eq!(descriptor.code, "runtime_db_locked");
    assert!(!descriptor.retryable);
    assert_eq!(descriptor.safe_context["operation"], "unknown");
    assert_eq!(descriptor.safe_context["phase"], "unknown");
    assert_eq!(
        descriptor.safe_context["persistence_certainty"],
        "indeterminate"
    );

    // Busy with persistence evidence keeps the observed phase.
    let rolled_back = mark_persistence_failure(
        locked,
        PersistenceCertainty::DefinitelyNotCommitted,
        PersistenceFailurePhase::Callback,
        None,
    );
    let descriptor = describe_runtime_error(&rolled_back);
    assert_eq!(descriptor.code, "runtime_db_busy");
    assert!(descriptor.retryable);
    assert_eq!(descriptor.safe_context["phase"], "callback");
    assert_eq!(
        descriptor.safe_context["persistence_certainty"],
        "definitely_not_committed"
    );
}
#[test]
fn storage_busy_retry_policy_bounds_backoff_and_excludes_indeterminate() {
    use std::time::Duration;

    let busy = AnyhowError::new(RuntimeDbRetryableError::new(
        "task preparation commit",
        std::path::Path::new("runtime.sqlite"),
        "database is locked",
    ));
    let mut policy = StorageBusyRetry::new();
    assert!(policy.record_attempt_and_should_retry(&busy));
    assert_eq!(policy.next_backoff(), Duration::from_millis(50));
    assert!(policy.record_attempt_and_should_retry(&busy));
    assert_eq!(policy.next_backoff(), Duration::from_millis(100));
    assert!(!policy.record_attempt_and_should_retry(&busy));

    // Ambiguous outcomes are never safe to replay.
    let indeterminate = crate::runtime_db::persistence::mark_persistence_failure(
        busy,
        PersistenceCertainty::Indeterminate,
        PersistenceFailurePhase::Commit,
        None,
    );
    assert!(!is_retryable_storage_busy(&indeterminate));
    // Unrelated errors never consume the retry budget.
    assert!(!is_retryable_storage_busy(&AnyhowError::msg("unrelated")));
}

#[test]
fn context_budget_descriptor_preserves_typed_numeric_evidence_without_input() {
    let error = AnyhowError::from(
        crate::context::ContextPlanningError::PinnedMinimumOverBudget {
            budget_estimated_tokens: 3968,
            pinned_minimum_estimated_tokens: 6382,
        },
    )
    .context(crate::prompt::ContextBuildBudget {
        configured_estimated_tokens: 4096,
        effective_estimated_tokens: 3968,
        runtime_time_reserved_tokens: 128,
    })
    .context("INPUT_SECRET /private/input https://example.com/?token=SECRET");

    assert!(error.is::<crate::context::ContextPlanningError>());
    let descriptor = describe_runtime_error(&error);
    assert_eq!(descriptor.domain, RuntimeErrorDomain::Validation);
    assert_eq!(descriptor.code, "context_pinned_minimum_over_budget");
    assert!(!descriptor.retryable);
    assert_eq!(descriptor.safe_context["phase"], "context_build");
    assert_eq!(
        descriptor.safe_context["recovery_disposition"],
        "stop_until_input_change"
    );
    assert_eq!(
        descriptor.safe_context["configured_budget_estimated_tokens"],
        "4096"
    );
    assert_eq!(
        descriptor.safe_context["effective_budget_estimated_tokens"],
        "3968"
    );
    assert_eq!(
        descriptor.safe_context["runtime_time_reserved_tokens"],
        "128"
    );
    assert_eq!(
        descriptor.safe_context["pinned_minimum_estimated_tokens"],
        "6382"
    );
    assert_eq!(descriptor.safe_context["deficit_estimated_tokens"], "2414");
    assert!(descriptor.source_chain.is_empty());
    let serialized = serde_json::to_string(&descriptor).unwrap();
    for secret in ["INPUT_SECRET", "/private/input", "example.com", "SECRET"] {
        assert!(!serialized.contains(secret), "{serialized}");
    }
}

#[test]
fn context_budget_classification_requires_typed_planning_error() {
    let descriptor = describe_runtime_error(&AnyhowError::msg(
        "pinned_minimum_over_budget: budget=3968, pinned_minimum=6382",
    ));
    assert_eq!(descriptor.domain, RuntimeErrorDomain::Unknown);
    assert_eq!(descriptor.code, "runtime_error");

    let error = AnyhowError::from(
        crate::context::ContextPlanningError::PinnedMinimumOverBudget {
            budget_estimated_tokens: 8,
            pinned_minimum_estimated_tokens: 9,
        },
    );
    let descriptor = describe_runtime_error(&error);
    assert_eq!(descriptor.code, "context_pinned_minimum_over_budget");
    assert_eq!(
        descriptor.safe_context["effective_budget_estimated_tokens"],
        "8"
    );
    assert!(!descriptor
        .safe_context
        .contains_key("configured_budget_estimated_tokens"));
}

#[test]
fn archive_fetch_descriptor_keeps_safe_cause_with_long_package() {
    let cause = AnyhowError::msg(
        "wrapper\nfailed https://user:secret@example.com/archive?token=secret#secret",
    );
    let context = crate::skills::RemoteSkillArchiveFetchFailed::new(&"包".repeat(1000), &cause);
    let error = cause
        .context(context)
        .context("template skill installation failed");
    let descriptor = describe_runtime_error(&error);
    assert_eq!(descriptor.domain, RuntimeErrorDomain::Io);
    assert_eq!(descriptor.code, "remote_skill_archive_fetch_failed");
    assert!(!descriptor.retryable);
    assert!(descriptor.operator_message.contains("example.com/archive"));
    assert!(descriptor.operator_message.chars().count() <= 512);
    assert!(descriptor.safe_context["package"].chars().count() <= 96);
    let json = serde_json::to_string(&descriptor).unwrap();
    assert!(!json.contains("secret"), "{json}");
    assert!(!json.contains("user:"), "{json}");
    assert!(descriptor
        .source_chain
        .iter()
        .any(|cause| cause.contains("archive fetch")));
    assert!(descriptor.recovery_hint.unwrap().contains("archive"));
}

#[test]
fn typed_runtime_error_survives_anyhow_context() {
    let error = AnyhowError::from(
        RuntimeError::not_found("task_not_found", "task task_123 not found")
            .with_safe_context("task_id", "task_123"),
    )
    .context("failed to read task status");

    let descriptor = describe_runtime_error(&error);

    assert_eq!(descriptor.domain, RuntimeErrorDomain::NotFound);
    assert_eq!(descriptor.code, "task_not_found");
    assert_eq!(descriptor.safe_context["task_id"], "task_123");
    assert!(descriptor
        .source_chain
        .iter()
        .any(|message| message == "failed to read task status"));
}

#[test]
fn indeterminate_persistence_overrides_retryable_errors_and_outer_runtime_context() {
    use crate::runtime_db::persistence::mark_persistence_failure;
    use std::path::Path;

    let cases = [
        (
            AnyhowError::new(RuntimeDbRetryableError::new(
                "committing transaction",
                Path::new("/private/agent/runtime.sqlite"),
                "database is locked",
            )),
            PersistenceFailurePhase::Commit,
            "commit",
        ),
        (
            AnyhowError::new(RuntimeStateTransitionConflict::revision(
                "agent-1",
                "agent_state_revision_conflict",
                Some(1),
                Some(2),
                true,
            )),
            PersistenceFailurePhase::Rollback,
            "rollback",
        ),
    ];
    for (cause, phase, expected_phase) in cases {
        let error =
            mark_persistence_failure(cause, PersistenceCertainty::Indeterminate, phase, None)
                .context(RuntimeError::new(
                    RuntimeErrorDomain::Runtime,
                    "outer_command_failed",
                    "outer command failed",
                ));

        let descriptor = describe_runtime_error(&error);

        assert_eq!(descriptor.domain, RuntimeErrorDomain::Storage);
        assert_eq!(descriptor.code, "runtime_db_outcome_unknown");
        assert!(!descriptor.retryable);
        assert_eq!(descriptor.safe_context["certainty"], "indeterminate");
        assert_eq!(descriptor.safe_context["phase"], expected_phase);
        assert!(descriptor
            .recovery_hint
            .unwrap()
            .contains("original operation"));
        assert!(error.downcast_ref::<PersistenceFailure>().is_some());
        if phase == PersistenceFailurePhase::Commit {
            assert!(error.downcast_ref::<RuntimeDbRetryableError>().is_some());
            assert_eq!(
                descriptor.safe_context["operation"],
                "committing transaction"
            );
            assert!(!descriptor.source_chain.join(" ").contains("/private/agent"));
        } else {
            assert!(error
                .downcast_ref::<RuntimeStateTransitionConflict>()
                .is_some());
        }
    }
}

#[test]
fn definitely_uncommitted_persistence_keeps_existing_retry_classification() {
    use crate::runtime_db::persistence::mark_persistence_failure;
    use std::path::Path;

    let cases = [
        (
            AnyhowError::new(RuntimeDbRetryableError::new(
                "beginning transaction",
                Path::new("runtime.sqlite"),
                "database is locked",
            )),
            "runtime_db_busy",
        ),
        (
            AnyhowError::new(RuntimeStateTransitionConflict::revision(
                "agent-1",
                "agent_state_revision_conflict",
                Some(1),
                Some(2),
                true,
            )),
            "agent_state_revision_conflict",
        ),
    ];
    for (cause, expected_code) in cases {
        let error = mark_persistence_failure(
            cause,
            PersistenceCertainty::DefinitelyNotCommitted,
            PersistenceFailurePhase::Callback,
            None,
        );
        let descriptor = describe_runtime_error(&error);

        assert_eq!(descriptor.code, expected_code);
        assert!(descriptor.retryable);
    }
}

#[test]
fn wait_owner_uniqueness_violation_is_retryable() {
    let error = AnyhowError::from(rusqlite::Error::SqliteFailure(
        rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CONSTRAINT),
        Some(
            "UNIQUE constraint failed: wait_conditions.agent_id, wait_conditions.work_item_id"
                .into(),
        ),
    ))
    .context("runtime db transaction rolled back");

    let descriptor = describe_runtime_error(&error);

    assert_eq!(descriptor.domain, RuntimeErrorDomain::Storage);
    assert_eq!(descriptor.code, "wait_condition_owner_conflict");
    assert!(descriptor.retryable);
}

#[test]
fn wait_owner_uniqueness_violation_matches_rendered_message_fallback() {
    let error = AnyhowError::msg("UNIQUE constraint failed: wait_conditions.agent_id");

    let descriptor = describe_runtime_error(&error);

    assert_eq!(descriptor.code, "wait_condition_owner_conflict");
    assert!(descriptor.retryable);
}

#[test]
fn trigger_message_uniqueness_violation_is_not_owner_conflict() {
    let error = AnyhowError::from(rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CONSTRAINT),
            Some(
                "UNIQUE constraint failed: wait_conditions.agent_id, wait_conditions.trigger_message_id"
                    .into(),
            ),
        ))
        .context("runtime db transaction rolled back");

    let descriptor = describe_runtime_error(&error);

    assert_ne!(descriptor.code, "wait_condition_owner_conflict");
    assert!(!descriptor.retryable);
}

#[test]
fn trigger_message_uniqueness_violation_is_not_owner_conflict_rendered() {
    let error = AnyhowError::msg(
        "UNIQUE constraint failed: wait_conditions.agent_id, wait_conditions.trigger_message_id",
    );

    let descriptor = describe_runtime_error(&error);

    assert_ne!(descriptor.code, "wait_condition_owner_conflict");
    assert!(!descriptor.retryable);
}

#[test]
fn typed_runtime_error_is_detected_when_used_as_anyhow_context() {
    let error = AnyhowError::msg("template selector is invalid").context(
        RuntimeError::new(
            RuntimeErrorDomain::Task,
            "agent_invocation_failed",
            "failed to invoke agent",
        )
        .with_safe_context("task_id", "task_123"),
    );

    let descriptor = describe_runtime_error(&error);

    assert_eq!(descriptor.domain, RuntimeErrorDomain::Task);
    assert_eq!(descriptor.code, "agent_invocation_failed");
    assert_eq!(descriptor.safe_context["task_id"], "task_123");
    assert!(descriptor
        .source_chain
        .iter()
        .any(|message| message == "template selector is invalid"));
}

#[test]
fn source_chain_is_bounded_deduplicated_and_redacted() {
    let error = AnyhowError::msg(
            "failed for /home/operator/private/config.json at https://user:secret@example.test/path?token=secret",
        )
        .context("Authorization: Bearer top-secret")
        .context("outer failure");

    let descriptor = describe_runtime_error(&error);
    let rendered = descriptor.source_chain.join(" ");

    assert!(descriptor.source_chain.len() <= SOURCE_CHAIN_MAX_ENTRIES);
    assert!(!rendered.contains("/home/operator"));
    assert!(!rendered.contains("top-secret"));
    assert!(!rendered.contains("user:secret"));
    assert!(!rendered.contains("?token="));
}

#[test]
fn unknown_errors_fail_closed_for_retryability() {
    let descriptor = describe_runtime_error(&AnyhowError::msg("unexpected failure"));

    assert_eq!(descriptor.domain, RuntimeErrorDomain::Unknown);
    assert_eq!(descriptor.code, "runtime_error");
    assert!(!descriptor.retryable);
}

#[test]
fn tool_error_source_chain_does_not_serialize_details() {
    let error = AnyhowError::from(
        ToolError::new("provider_failed", "provider request failed")
            .with_details(serde_json::json!({"authorization": "secret-value"})),
    )
    .context("tool dispatch failed");

    let descriptor = describe_runtime_error(&error);
    let rendered = descriptor.source_chain.join(" ");

    assert!(rendered.contains("tool dispatch failed"));
    assert!(rendered.contains("provider request failed"));
    assert!(!rendered.contains("secret-value"));
    assert!(!rendered.contains("authorization"));
}

#[test]
fn canonical_and_revision_mismatch_errors_are_typed_and_retryable_unless_indeterminate() {
    use crate::runtime::{
        resident_scheduling::{SchedulingFamily, SchedulingKey},
        resident_task::{TaskFamily, TaskKey},
        resident_work::{WorkFamily, WorkKey},
        TaskTransitionRetryExhausted,
    };
    use crate::runtime_db::{
        scheduling_snapshot::SchedulingSnapshotError, task_snapshot::TaskSnapshotError,
        work_snapshot::WorkSnapshotError, PersistenceFailurePhase,
    };

    let task_changed = AnyhowError::new(TaskSnapshotError::CanonicalChanged(TaskKey::new(
        TaskFamily::Task,
        "task-4707",
    )));
    let descriptor = describe_runtime_error(&task_changed);
    assert_eq!(descriptor.domain, RuntimeErrorDomain::Task);
    assert_eq!(descriptor.code, "task_canonical_changed");
    assert!(descriptor.retryable);
    assert_eq!(descriptor.safe_context["record_id"], "task-4707");

    let task_rev = AnyhowError::new(TaskSnapshotError::RevisionMismatch {
        expected: 2,
        actual: Some(3),
    });
    let descriptor = describe_runtime_error(&task_rev);
    assert_eq!(descriptor.domain, RuntimeErrorDomain::Task);
    assert_eq!(descriptor.code, "task_revision_mismatch");
    assert!(descriptor.retryable);

    let exhausted = AnyhowError::new(TaskTransitionRetryExhausted::new(AnyhowError::new(
        TaskSnapshotError::CanonicalChanged(TaskKey::new(TaskFamily::Task, "task-exhausted")),
    )));
    let descriptor = describe_runtime_error(&exhausted);
    assert_eq!(descriptor.domain, RuntimeErrorDomain::Task);
    assert_eq!(descriptor.code, "task_canonical_changed");
    assert!(descriptor.retryable);

    let work_changed = AnyhowError::new(WorkSnapshotError::CanonicalChanged {
        key: WorkKey::new(WorkFamily::Work, "work-4707"),
        record: "work-4707".into(),
        seed: None,
        expected: "old".into(),
        actual: "new".into(),
    });
    let descriptor = describe_runtime_error(&work_changed);
    assert_eq!(descriptor.domain, RuntimeErrorDomain::Conflict);
    assert_eq!(descriptor.code, "work_canonical_changed");
    assert!(descriptor.retryable);
    assert_eq!(descriptor.safe_context["record_id"], "work-4707");

    let work_rev = AnyhowError::new(WorkSnapshotError::RevisionMismatch {
        expected: 4,
        actual: 5,
    });
    let descriptor = describe_runtime_error(&work_rev);
    assert_eq!(descriptor.domain, RuntimeErrorDomain::Conflict);
    assert_eq!(descriptor.code, "work_revision_mismatch");
    assert!(descriptor.retryable);

    let sched_changed = AnyhowError::new(SchedulingSnapshotError::CanonicalChanged(
        SchedulingKey::new(SchedulingFamily::Timer, "timer-4707"),
    ));
    let descriptor = describe_runtime_error(&sched_changed);
    assert_eq!(descriptor.domain, RuntimeErrorDomain::Conflict);
    assert_eq!(descriptor.code, "scheduling_canonical_changed");
    assert!(descriptor.retryable);
    assert_eq!(descriptor.safe_context["record_id"], "timer-4707");

    let sched_rev = AnyhowError::new(SchedulingSnapshotError::RevisionMismatch {
        expected: 1,
        actual: Some(2),
    });
    let descriptor = describe_runtime_error(&sched_rev);
    assert_eq!(descriptor.domain, RuntimeErrorDomain::Conflict);
    assert_eq!(descriptor.code, "scheduling_revision_mismatch");
    assert!(descriptor.retryable);

    let indeterminate = holon_storage::persistence::mark_persistence_failure(
        AnyhowError::new(WorkSnapshotError::CanonicalChanged {
            key: WorkKey::new(WorkFamily::Work, "work-indeterminate"),
            record: "work-indeterminate".into(),
            seed: None,
            expected: "old".into(),
            actual: "new".into(),
        }),
        PersistenceCertainty::Indeterminate,
        PersistenceFailurePhase::Commit,
        None,
    );
    let descriptor = describe_runtime_error(&indeterminate);
    assert_eq!(descriptor.domain, RuntimeErrorDomain::Storage);
    assert!(!descriptor.retryable);

    let wrapped_indeterminate = AnyhowError::new(TaskTransitionRetryExhausted::new(indeterminate));
    let descriptor = describe_runtime_error(&wrapped_indeterminate);
    assert!(!descriptor.retryable);
}

#[test]
fn non_locked_sqlite_host_unavailable_and_task_snapshot_errors_have_stable_sanitized_codes() {
    use crate::runtime::resident_task::{TaskFamily, TaskKey};
    use crate::runtime_db::task_snapshot::TaskSnapshotError;

    let sqlite_trigger = AnyhowError::new(rusqlite::Error::SqliteFailure(
        rusqlite::ffi::Error {
            code: rusqlite::ffi::ErrorCode::ConstraintViolation,
            extended_code: 1811,
        },
        Some("private trigger detail /secret/runtime.db".into()),
    ));
    let descriptor = describe_runtime_error(&sqlite_trigger);
    assert_eq!(descriptor.domain, RuntimeErrorDomain::Storage);
    assert_eq!(descriptor.code, "runtime_db_constraint");
    assert!(!descriptor.retryable);
    assert_eq!(
        descriptor.operator_message,
        "runtime database constraint failed"
    );
    assert_eq!(descriptor.safe_context["sqlite_code"], "19");
    assert_eq!(descriptor.safe_context["sqlite_extended_code"], "1811");
    assert!(!descriptor.source_chain.is_empty());
    assert!(!descriptor
        .operator_message
        .contains("private trigger detail"));
    assert!(!descriptor.operator_message.contains("/secret/runtime.db"));
    let serialized = serde_json::to_string(&descriptor).unwrap();
    assert!(!serialized.contains("/secret/runtime.db"));

    let host_gone =
        AnyhowError::new(crate::host::RuntimeHostUnavailable).context("sensitive caller context");
    let descriptor = describe_runtime_error(&host_gone);
    assert_eq!(descriptor.domain, RuntimeErrorDomain::Runtime);
    assert_eq!(descriptor.code, "runtime_host_unavailable");
    assert!(!descriptor.retryable);
    assert!(descriptor.source_chain.is_empty());

    let retired = AnyhowError::new(TaskSnapshotError::RetiredScope);
    let descriptor = describe_runtime_error(&retired);
    assert_eq!(descriptor.domain, RuntimeErrorDomain::Conflict);
    assert_eq!(descriptor.code, "task_scope_retired");
    assert!(!descriptor.retryable);

    let foreign = AnyhowError::new(TaskSnapshotError::ForeignRecord(TaskKey::new(
        TaskFamily::Task,
        "task-foreign",
    )));
    let descriptor = describe_runtime_error(&foreign);
    assert_eq!(descriptor.domain, RuntimeErrorDomain::Task);
    assert_eq!(descriptor.code, "task_foreign_record");
    assert!(!descriptor.retryable);
    assert_eq!(descriptor.safe_context["record_id"], "task-foreign");
}

#[test]
fn public_deletion_diagnostic_context_separates_acceptance_certainty_taxonomy_and_redacts_secrets()
{
    use crate::runtime_db::deletion_admission::DeletionAdmissionExecutionUnsettled;
    use crate::runtime_db::persistence::mark_persistence_failure;
    use crate::runtime_error::{
        attach_public_deletion_diagnostic, DeletionAcceptanceCertainty,
        PublicAgentDeletionDiagnosticContext,
    };

    // 1. Indeterminate commit takes precedence over nested SQLITE_BUSY_SNAPSHOT;
    //    deletion acceptance is unknown while persistence_certainty is indeterminate.
    let busy_snapshot = || {
        AnyhowError::new(rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY_SNAPSHOT),
            Some("SELECT * FROM agent_deletion_jobs WHERE path='/secret/runtime.db'".into()),
        ))
    };
    let indeterminate_tx = attach_public_deletion_diagnostic(
        mark_persistence_failure(
            busy_snapshot(),
            PersistenceCertainty::Indeterminate,
            PersistenceFailurePhase::Commit,
            None,
        ),
        PublicAgentDeletionDiagnosticContext {
            agent_id: "reborn-cli".into(),
            identity_incarnation: Some(1),
            deletion_stage: "job_transaction",
            operation: "agent_deletion.job_transaction",
            default_phase: "commit",
            deletion_accepted: DeletionAcceptanceCertainty::Unknown,
            deletion_id: None,
            deletion_job_created: None,
        },
    );
    let desc = describe_runtime_error(&indeterminate_tx);
    assert_eq!(desc.code, "runtime_db_outcome_unknown");
    assert!(!desc.retryable);
    assert_eq!(desc.safe_context["actor"], "control_request");
    assert_eq!(desc.safe_context["deletion_stage"], "job_transaction");
    assert_eq!(
        desc.safe_context["operation"],
        "agent_deletion.job_transaction"
    );
    assert_eq!(desc.safe_context["phase"], "commit");
    assert_eq!(desc.safe_context["deletion_accepted"], "unknown");
    assert_eq!(desc.safe_context["persistence_certainty"], "indeterminate");
    assert_eq!(desc.safe_context["sqlite_code"], "5");
    assert_eq!(desc.safe_context["sqlite_extended_code"], "517");
    assert_eq!(desc.safe_context["sqlite_code_status"], "present");
    assert_eq!(desc.safe_context["error_category"], "sqlite_lock");

    // 2. Confirmed rollback on SQLITE_BUSY_SNAPSHOT stays retryable runtime_db_busy,
    //    while bare SQLITE_LOCKED without transaction marker stays non-retryable runtime_db_locked.
    let rolled_back_busy = attach_public_deletion_diagnostic(
        mark_persistence_failure(
            busy_snapshot(),
            PersistenceCertainty::DefinitelyNotCommitted,
            PersistenceFailurePhase::Begin,
            None,
        ),
        PublicAgentDeletionDiagnosticContext {
            agent_id: "reborn-cli".into(),
            identity_incarnation: Some(1),
            deletion_stage: "job_transaction",
            operation: "agent_deletion.job_transaction",
            default_phase: "begin",
            deletion_accepted: DeletionAcceptanceCertainty::NotAccepted,
            deletion_id: None,
            deletion_job_created: None,
        },
    );
    let busy_desc = describe_runtime_error(&rolled_back_busy);
    assert_eq!(busy_desc.code, "runtime_db_busy");
    assert!(busy_desc.retryable);
    assert_eq!(busy_desc.safe_context["deletion_accepted"], "not_accepted");
    assert_eq!(
        busy_desc.safe_context["persistence_certainty"],
        "definitely_not_committed"
    );

    let bare_locked = attach_public_deletion_diagnostic(
        AnyhowError::new(rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_LOCKED),
            Some("database table is locked".into()),
        )),
        PublicAgentDeletionDiagnosticContext {
            agent_id: "reborn-cli".into(),
            identity_incarnation: Some(1),
            deletion_stage: "read_after_submit",
            operation: "deletion_response.resource_counts",
            default_phase: "read_after_submit",
            deletion_accepted: DeletionAcceptanceCertainty::Accepted,
            deletion_id: Some("del_123".into()),
            deletion_job_created: Some(true),
        },
    );
    let locked_desc = describe_runtime_error(&bare_locked);
    assert_eq!(locked_desc.code, "runtime_db_locked");
    assert!(!locked_desc.retryable);
    assert_eq!(locked_desc.safe_context["deletion_accepted"], "accepted");
    assert_eq!(locked_desc.safe_context["commit_state"], "committed");
    assert_eq!(
        locked_desc.safe_context["persistence_certainty"],
        "indeterminate"
    );
    assert_eq!(
        locked_desc.safe_context["missing_evidence"],
        "no_transaction_marker"
    );
    assert_eq!(locked_desc.safe_context["sqlite_code"], "6");
    assert_eq!(locked_desc.safe_context["sqlite_code_status"], "present");

    // 3. Missing SQLite numeric code in rolled-back callback and post-accept read_after_submit,
    //    plus strict redaction of SQL, paths, credentials, and raw chains.
    let unsettled_callback = attach_public_deletion_diagnostic(
        mark_persistence_failure(
            AnyhowError::new(DeletionAdmissionExecutionUnsettled::new(
                "no_matching_terminal_evidence",
                "unknown_execution: SELECT token FROM /secret/dir/runtime.db Authorization: Bearer sk-secret-999"
                    .into(),
            )),
            PersistenceCertainty::DefinitelyNotCommitted,
            PersistenceFailurePhase::Callback,
            None,
        ),
        PublicAgentDeletionDiagnosticContext {
            agent_id: "reborn-cli".into(),
            identity_incarnation: Some(1),
            deletion_stage: "job_transaction",
            operation: "agent_deletion.job_transaction",
            default_phase: "callback",
            deletion_accepted: DeletionAcceptanceCertainty::NotAccepted,
            deletion_id: None,
            deletion_job_created: None,
        },
    );
    let unsettled_desc = describe_runtime_error(&unsettled_callback);
    assert_eq!(
        crate::host::PublicAgentError::Runtime(unsettled_callback).to_string(),
        "runtime database operation failed"
    );
    assert_eq!(unsettled_desc.code, "runtime_db_error");
    assert!(!unsettled_desc.retryable);
    assert_eq!(
        unsettled_desc.safe_context["deletion_accepted"],
        "not_accepted"
    );
    assert_eq!(
        unsettled_desc.safe_context["persistence_certainty"],
        "definitely_not_committed"
    );
    assert_eq!(unsettled_desc.safe_context["sqlite_code_status"], "missing");
    assert!(!unsettled_desc.safe_context.contains_key("sqlite_code"));
    assert!(!unsettled_desc
        .safe_context
        .contains_key("sqlite_extended_code"));
    assert_eq!(
        unsettled_desc.safe_context["error_category"],
        "deletion_execution_unsettled"
    );
    assert_eq!(
        unsettled_desc.safe_context["missing_evidence"],
        "no_matching_terminal_evidence"
    );
    assert!(unsettled_desc.source_chain.is_empty());

    let owner_mismatch_callback = attach_public_deletion_diagnostic(
        mark_persistence_failure(
            AnyhowError::new(DeletionAdmissionExecutionUnsettled::new(
                "state_owner_mismatch",
                "unknown_execution: state owner mismatch /secret/owner.db".into(),
            )),
            PersistenceCertainty::DefinitelyNotCommitted,
            PersistenceFailurePhase::Callback,
            None,
        ),
        PublicAgentDeletionDiagnosticContext {
            agent_id: "reborn-cli".into(),
            identity_incarnation: Some(1),
            deletion_stage: "job_transaction",
            operation: "agent_deletion.job_transaction",
            default_phase: "callback",
            deletion_accepted: DeletionAcceptanceCertainty::NotAccepted,
            deletion_id: None,
            deletion_job_created: None,
        },
    );
    let owner_mismatch_desc = describe_runtime_error(&owner_mismatch_callback);
    assert_eq!(
        owner_mismatch_desc.safe_context["error_category"],
        "deletion_execution_unsettled"
    );
    assert_eq!(
        owner_mismatch_desc.safe_context["missing_evidence"],
        "state_owner_mismatch"
    );

    // Unmarked reader-pool timeout on `read_after_submit` keeps `runtime_db_busy`,
    // `retryable=true`, and `deletion_accepted=accepted`, while reporting
    // `persistence_certainty=unknown` rather than synthesizing transaction rollback certainty.
    let unmarked_reader_busy = attach_public_deletion_diagnostic(
        AnyhowError::new(RuntimeDbRetryableError::new(
            "reader pool checkout",
            std::path::Path::new("/secret/runtime.sqlite"),
            "timed out waiting for reader connection",
        )),
        PublicAgentDeletionDiagnosticContext {
            agent_id: "reborn-cli".into(),
            identity_incarnation: Some(1),
            deletion_stage: "read_after_submit",
            operation: "deletion_response.resource_counts",
            default_phase: "read_after_submit",
            deletion_accepted: DeletionAcceptanceCertainty::Accepted,
            deletion_id: Some("del_reader_busy_1".into()),
            deletion_job_created: Some(true),
        },
    );
    assert_eq!(
        crate::host::PublicAgentError::Runtime(attach_public_deletion_diagnostic(
            AnyhowError::new(RuntimeDbRetryableError::new(
                "reader pool checkout",
                std::path::Path::new("/secret/runtime.sqlite"),
                "timed out waiting for reader connection",
            )),
            PublicAgentDeletionDiagnosticContext {
                agent_id: "reborn-cli".into(),
                identity_incarnation: Some(1),
                deletion_stage: "read_after_submit",
                operation: "deletion_response.resource_counts",
                default_phase: "read_after_submit",
                deletion_accepted: DeletionAcceptanceCertainty::Accepted,
                deletion_id: Some("del_reader_busy_1".into()),
                deletion_job_created: Some(true),
            },
        ))
        .to_string(),
        "runtime database is temporarily busy"
    );
    let unmarked_reader_desc = describe_runtime_error(&unmarked_reader_busy);
    assert_eq!(unmarked_reader_desc.code, "runtime_db_busy");
    assert!(unmarked_reader_desc.retryable);
    assert_eq!(
        unmarked_reader_desc.safe_context["deletion_accepted"],
        "accepted"
    );
    assert_eq!(
        unmarked_reader_desc.safe_context["commit_state"],
        "committed"
    );
    assert_eq!(
        unmarked_reader_desc.safe_context["persistence_certainty"],
        "unknown"
    );
    assert_eq!(
        unmarked_reader_desc.safe_context["operation"],
        "deletion_response.resource_counts"
    );
    assert_eq!(
        unmarked_reader_desc.recovery_hint.as_deref(),
        Some("inspect current deletion status; deletion was already accepted")
    );

    let post_accept_non_sqlite = attach_public_deletion_diagnostic(
        anyhow::anyhow!(
            "SELECT * FROM deletion_resources WHERE db='/tmp/private/runtime.db' AND auth='Bearer sk-top-secret'"
        ),
        PublicAgentDeletionDiagnosticContext {
            agent_id: "reborn-cli".into(),
            identity_incarnation: Some(1),
            deletion_stage: "read_after_submit",
            operation: "deletion_response.resource_counts",
            default_phase: "read_after_submit",
            deletion_accepted: DeletionAcceptanceCertainty::Accepted,
            deletion_id: Some("del_accepted_1".into()),
            deletion_job_created: Some(true),
        },
    );
    let post_desc = describe_runtime_error(&post_accept_non_sqlite);
    assert_eq!(post_desc.safe_context["deletion_accepted"], "accepted");
    assert_eq!(post_desc.safe_context["deletion_id"], "del_accepted_1");
    assert_eq!(post_desc.safe_context["deletion_job_created"], "true");
    assert_eq!(post_desc.safe_context["persistence_certainty"], "unknown");
    assert_eq!(post_desc.safe_context["commit_state"], "committed");
    assert_eq!(post_desc.safe_context["sqlite_code_status"], "missing");
    assert_eq!(post_desc.safe_context["error_category"], "runtime_internal");
    assert!(post_desc.source_chain.is_empty());

    let lost_receipt = attach_public_deletion_diagnostic(
        AnyhowError::new(crate::host::ExternalMutationWorkerStopped),
        PublicAgentDeletionDiagnosticContext {
            agent_id: "reborn-cli".into(),
            identity_incarnation: None,
            deletion_stage: "unknown",
            operation: "agent_deletion.await_mutation_worker",
            default_phase: "unknown",
            deletion_accepted: DeletionAcceptanceCertainty::Unknown,
            deletion_id: None,
            deletion_job_created: None,
        },
    );
    let lost_desc = describe_runtime_error(&lost_receipt);
    assert_eq!(lost_desc.safe_context["deletion_stage"], "unknown");
    assert_eq!(lost_desc.safe_context["stage"], "unknown");
    assert_eq!(lost_desc.safe_context["phase"], "unknown");
    assert_eq!(lost_desc.safe_context["deletion_accepted"], "unknown");
    assert_eq!(lost_desc.safe_context["commit_state"], "unknown");
    assert_eq!(lost_desc.safe_context["persistence_certainty"], "unknown");
    assert_eq!(
        lost_desc.safe_context["operation"],
        "agent_deletion.await_mutation_worker"
    );
    assert_eq!(
        lost_desc.safe_context["error_category"],
        "mutation_worker_stopped"
    );

    for descriptor in [
        &desc,
        &unsettled_desc,
        &owner_mismatch_desc,
        &unmarked_reader_desc,
        &post_desc,
        &lost_desc,
    ] {
        let serialized = serde_json::to_string(descriptor).unwrap();
        for forbidden in [
            "SELECT",
            "/secret",
            "/tmp/private",
            "runtime.db",
            "Bearer",
            "sk-secret",
            "sk-top-secret",
        ] {
            assert!(
                !serialized.contains(forbidden),
                "redaction violated for {forbidden:?}: {serialized}"
            );
        }
    }
}
