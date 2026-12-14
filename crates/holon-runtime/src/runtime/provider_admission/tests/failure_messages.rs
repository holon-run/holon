use super::*;
use crate::runtime_error::{describe_runtime_error, RuntimeError, RuntimeErrorDomain};

fn rejection(denial: Option<LocalDispatchDenial>, disposition: &str) -> anyhow::Error {
    let diagnostic = match denial {
        Some(denial) => anyhow::Error::new(DispatchDeferred(denial, None)),
        None => anyhow::anyhow!("legacy admission diagnostic"),
    };
    diagnostic.context(
        RuntimeError::new(
            RuntimeErrorDomain::Conflict,
            "provider_dispatch_rejected",
            "Local provider dispatch admission rejected this send before IO.",
        )
        .with_safe_context("recovery_disposition", disposition),
    )
}

#[test]
fn revision_dispatch_failure_has_explicit_receipt_and_reentry_exit() {
    use crate::runtime_db::provider_admission::ProviderDispatchRejection;
    for reason in [
        ProviderDispatchRejection::WorkItemRevisionMismatch,
        ProviderDispatchRejection::WorkItemRevisionDrift,
    ] {
        let error = rejection(
            Some(LocalDispatchDenial::Dispatch(
                ProviderRecoveryDispatchDenial::StaleExecution(reason),
            )),
            "execution_reentry",
        );
        let before = serde_json::to_value(describe_runtime_error(&error)).unwrap();
        let summary = RuntimeHandle::concise_runtime_failure_text(&operator(), &error);
        assert!(summary.contains("input was received"));
        assert!(summary.contains("local source revision fault"));
        assert!(summary.contains("re-enters the queue"));
        assert!(summary.contains("pause it until the blocker is cleared"));
        assert!(!summary.contains("Automatic recovery has stopped"));
        assert_eq!(
            serde_json::to_value(describe_runtime_error(&error)).unwrap(),
            before
        );
    }
}

#[test]
fn local_dispatch_failure_messages_use_typed_reasons_without_changing_diagnostics() {
    let deadline = Utc::now() + Duration::minutes(10);
    for (denial, reason) in [
        (
            LocalDispatchDenial::ScopeCooling {
                not_before: deadline,
            },
            "The model channel is cooling down. This send was blocked.",
        ),
        (
            LocalDispatchDenial::EpisodeChanged,
            "A local safety check blocked this model send.",
        ),
        (
            LocalDispatchDenial::Dispatch(ProviderRecoveryDispatchDenial::StaleAdmission),
            "Model admission could not be verified. This send was blocked.",
        ),
        (
            LocalDispatchDenial::Reservation(ProviderRecoveryDispatchDenial::BudgetExhausted),
            "A local safety check blocked this model send.",
        ),
        (
            LocalDispatchDenial::UnknownDispatch,
            "A previous model request has an unknown outcome. This send was blocked.",
        ),
    ] {
        let error =
            rejection(Some(denial), "execution_reentry").context("private diagnostic detail");
        let before = serde_json::to_value(describe_runtime_error(&error)).unwrap();
        let mut message = operator();
        message.kind = MessageKind::TaskResult;
        let summary = RuntimeHandle::concise_runtime_failure_text(&message, &error);
        assert_eq!(
            summary,
            format!(
                "{reason} The WorkItem re-enters the queue automatically after this pre-IO stop; persistent conflicts pause it until the blocker is cleared."
            )
        );
        assert!(!summary.contains("task_result"));
        assert!(!summary.contains("before IO"));
        assert!(!summary.contains("private diagnostic detail"));
        let after = serde_json::to_value(describe_runtime_error(&error)).unwrap();
        assert_eq!(after, before);
        assert!(after["source_chain"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry
                .as_str()
                .unwrap()
                .contains("private diagnostic detail")));
    }
}

#[test]
fn local_dispatch_failure_summary_follows_recovery_disposition() {
    const COOLING_CHECK: &str = "The model channel is cooling down. This send was blocked. Check the diagnostics for recovery status.";
    const CONTINUE_REENTRY: &str = "The model request could not continue. The WorkItem re-enters the queue automatically after this pre-IO stop; persistent conflicts pause it until the blocker is cleared.";
    const CONTINUE_CHECK: &str =
        "The model request could not continue. Check the diagnostics for recovery status.";
    for (case, denial, disposition, expected) in [
        (
            "cooling_pause_requested",
            Some(LocalDispatchDenial::ScopeCooling {
                not_before: Utc::now() + Duration::minutes(10),
            }),
            "pause_requested",
            COOLING_CHECK,
        ),
        (
            "cooling_unset",
            Some(LocalDispatchDenial::ScopeCooling {
                not_before: Utc::now() + Duration::minutes(10),
            }),
            "",
            COOLING_CHECK,
        ),
        (
            "cooling_unknown",
            Some(LocalDispatchDenial::ScopeCooling {
                not_before: Utc::now() + Duration::minutes(10),
            }),
            "unknown",
            COOLING_CHECK,
        ),
        (
            "no_evidence_reentry",
            None,
            "execution_reentry",
            CONTINUE_REENTRY,
        ),
        (
            "no_evidence_pause_requested",
            None,
            "pause_requested",
            CONTINUE_CHECK,
        ),
        ("no_evidence_unset", None, "", CONTINUE_CHECK),
        ("no_evidence_unknown", None, "unknown", CONTINUE_CHECK),
    ] {
        let error = rejection(denial, disposition);
        assert_eq!(
            RuntimeHandle::concise_runtime_failure_text(&operator(), &error),
            expected,
            "case={case}"
        );
    }
}

#[test]
fn provider_io_failure_message_is_not_reclassified_from_error_text() {
    let error = anyhow::anyhow!(
        "ScopeCooling: Local provider dispatch admission rejected this send before IO."
    );
    assert_eq!(
        RuntimeHandle::concise_runtime_failure_text(&operator(), &error),
        // The generic summary keeps the real IO failure text and only applies
        // its existing enum-token normalization ("scopecooling"); it must not
        // adopt the local rejection wording from error text alone.
        "Turn failed while processing operator_prompt: scopecooling: Local provider dispatch admission rejected this send before IO."
    );
}

fn scope_already_attempted_rejection(
    denial: LocalDispatchDenial,
    safe_context: &[(&str, &str)],
    disposition: &str,
) -> anyhow::Error {
    let diagnostic = anyhow::Error::new(DispatchDeferred(denial, None));
    let mut runtime_error = RuntimeError::new(
        RuntimeErrorDomain::Conflict,
        "provider_dispatch_rejected",
        "Local provider dispatch admission rejected this send before IO.",
    )
    .with_safe_context("recovery_disposition", disposition);
    for (key, value) in safe_context {
        runtime_error = runtime_error.with_safe_context(*key, *value);
    }
    diagnostic.context(runtime_error)
}

#[test]
fn scope_already_attempted_summary_matches_retained_cause_and_rejection_surface() {
    const AUTH: &[(&str, &str)] = &[
        ("cause_code", "auth_error"),
        ("model_ref", "openai-codex@default/gpt-6.2-sol"),
        ("next_retry_at", "2026-11-19T07:46:00Z"),
        ("status", "401"),
    ];
    const GENERIC: &[(&str, &str)] = &[
        ("cause_code", "rate_limited"),
        ("model_ref", "route-a"),
        ("next_retry_at", "2026-11-19T09:00:00Z"),
    ];
    const GENERIC_429: &[(&str, &str)] = &[
        ("cause_code", "rate_limited"),
        ("model_ref", "route-a"),
        ("status", "429"),
    ];
    const NO_EVIDENCE: &[(&str, &str)] = &[];
    const STOPPED_BY_ADMISSION: &str =
        "This model request was stopped by local admission before any provider request was sent.";
    type SummaryRow<'a> = (
        &'a str,
        LocalDispatchDenial,
        &'a [(&'a str, &'a str)],
        Option<&'a str>,
        &'a [&'a str],
        &'a [&'a str],
    );
    let rows: [SummaryRow<'_>; 6] = [
        (
            "dispatch_auth",
            LocalDispatchDenial::Dispatch(ProviderRecoveryDispatchDenial::ScopeAlreadyAttempted),
            AUTH,
            None,
            &[
                "rejected the credential",
                "openai-codex@default/gpt-6.2-sol",
                "2026-11-19T07:46:00Z",
                "HTTP 401",
                "before any provider request was sent",
            ],
            &["local safety check", "blocker is cleared"],
        ),
        (
            "dispatch_generic",
            LocalDispatchDenial::Dispatch(ProviderRecoveryDispatchDenial::ScopeAlreadyAttempted),
            GENERIC,
            None,
            &["cause: rate_limited", "route-a", "2026-11-19T09:00:00Z"],
            &["local safety check", "credential"],
        ),
        (
            "dispatch_no_evidence",
            LocalDispatchDenial::Dispatch(ProviderRecoveryDispatchDenial::ScopeAlreadyAttempted),
            NO_EVIDENCE,
            Some(STOPPED_BY_ADMISSION),
            &[],
            &[],
        ),
        (
            "reservation_auth",
            LocalDispatchDenial::Reservation(ProviderRecoveryDispatchDenial::ScopeAlreadyAttempted),
            AUTH,
            None,
            &[
                "rejected the credential",
                "openai-codex@default/gpt-6.2-sol",
                "HTTP 401",
                "before any provider request was sent",
            ],
            &["local safety check", "blocker is cleared"],
        ),
        (
            "reservation_generic",
            LocalDispatchDenial::Reservation(ProviderRecoveryDispatchDenial::ScopeAlreadyAttempted),
            GENERIC_429,
            None,
            &["cause: rate_limited", "HTTP 429"],
            &["cooling down"],
        ),
        (
            "reservation_no_evidence",
            LocalDispatchDenial::Reservation(ProviderRecoveryDispatchDenial::ScopeAlreadyAttempted),
            NO_EVIDENCE,
            Some(STOPPED_BY_ADMISSION),
            &[],
            &[],
        ),
    ];
    for (case, denial, evidence, exact, contains, omits) in rows {
        // Without retained evidence a same-scope repeat may not infer a
        // channel failure, promise a cooldown window, or fall back to the
        // misleading local-blocker direction.
        let error = scope_already_attempted_rejection(denial, evidence, "execution_reentry");
        let summary = RuntimeHandle::concise_runtime_failure_text(&operator(), &error);
        if let Some(exact) = exact {
            assert_eq!(summary, exact, "case={case}");
        }
        for fragment in contains {
            assert!(
                summary.contains(fragment),
                "case={case}: missing {fragment}"
            );
        }
        for fragment in omits {
            assert!(
                !summary.contains(fragment),
                "case={case}: unexpected {fragment}"
            );
        }
    }
}
