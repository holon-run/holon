//! Read-only projection of local subscription evidence. No client or
//! credential provider is opened by a diagnostic query.

use super::{
    subscriptions::ExclusiveBindingDoctorContext, McpHostError, McpSubscriptionDiagnosis,
    McpSubscriptionDiagnosticItem, McpSubscriptionReasonCode as Reason,
    McpSubscriptionRecovery as Recovery, PersistedMcpSubscriptionConfig,
};
use holon_config::ConnectorConfigFile;
use holon_inbox::{
    BindingStatus, BindingStopReason, McpSubscriptionDiagnosticRow,
    McpSubscriptionFailureKind as Failure,
};
use uxc_mcp::McpError;

pub(super) const AUTHENTICATION_FAILED: &str = "AUTHENTICATION_FAILED";

const REBUILD: &str = "Check that the connector exists, the owner is granted this event and delivery mode, and the original arguments are still valid. Recreate manually only after fixing those prerequisites. Do not assume a new binding or generation inherits the old checkpoint; a new subscription can replay or miss events depending on the upstream start policy. Verify the new binding ID, generation, and active state, then compare received events against known upstream history. If the upstream start or history cannot be verified, continuity is unknown.";

pub(super) fn host_failure(error: &McpHostError, transport: &str) -> Option<Failure> {
    match error {
        McpHostError::InvalidArguments(_) => Some(Failure::InvalidConfiguration),
        McpHostError::Client(error) => client_failure(error, transport),
        _ => None,
    }
}

pub(super) fn client_failure(error: &McpError, transport: &str) -> Option<Failure> {
    match error {
        // A stdio plugin can report upstream authentication failure without an HTTP transport status.
        error
            if error.is_authentication()
                || (transport == "stdio"
                    && error.remote_category(&[AUTHENTICATION_FAILED])
                        == Some(AUTHENTICATION_FAILED)) =>
        {
            Some(Failure::CredentialsUnavailable)
        }
        error if error.http_status() == Some(409) => Some(Failure::UpstreamConflict),
        McpError::Configuration => Some(Failure::InvalidConfiguration),
        McpError::Timeout | McpError::Disconnected if transport == "streamable_http" => {
            Some(Failure::TemporaryNetworkFailure)
        }
        _ => None,
    }
}

pub(super) fn summarize(
    row: McpSubscriptionDiagnosticRow,
    connectors: Option<&ConnectorConfigFile>,
    exclusive: Option<&ExclusiveBindingDoctorContext>,
) -> McpSubscriptionDiagnosticItem {
    let config = row
        .config_json
        .as_deref()
        .and_then(|raw| serde_json::from_str::<PersistedMcpSubscriptionConfig>(raw).ok())
        .filter(|cfg| {
            !cfg.connector_id.trim().is_empty()
                && !cfg.event_name.trim().is_empty()
                && holon_config::McpDeliveryCapability::from_mode(&cfg.delivery_mode).is_some()
        });
    let has_checkpoint =
        row.has_checkpoint || exclusive.is_some_and(|ctx| ctx.stream_has_checkpoint);
    let gap_detected = row.gap_detected || exclusive.is_some_and(|ctx| ctx.stream_gap_detected);

    let source_error = exclusive.and_then(|ctx| ctx.source_error_code.as_deref());
    let stream_halted = exclusive.is_some_and(|ctx| ctx.stream_halted);
    let target_backpressure = exclusive.is_some_and(|ctx| ctx.target_backpressure);

    let reason = match (&config, row.status, row.stop_reason) {
        (None, _, _) => Reason::InvalidConfiguration,
        (_, BindingStatus::Paused, Some(BindingStopReason::RetiredOnTerminal)) => {
            Reason::RetiredOnTerminal
        }
        (_, BindingStatus::Paused, Some(BindingStopReason::Expired)) => Reason::Expired,
        (_, BindingStatus::Paused, Some(BindingStopReason::AuthorizationRevoked)) => {
            Reason::AuthorizationRevoked
        }
        (_, BindingStatus::Revoked, _) => Reason::Revoked,
        (Some(cfg), _, _)
            if connectors.is_some_and(|c| !c.instances.contains_key(&cfg.connector_id)) =>
        {
            Reason::MissingReference
        }
        (_, BindingStatus::Active, _) => match source_error {
            Some("GET_UPDATES_CONFLICT") => Reason::UpstreamConflict,
            Some("AUTHENTICATION_FAILED" | "PERMISSION_DENIED") => Reason::CredentialsUnavailable,
            Some("UPSTREAM_UNAVAILABLE" | "RATE_LIMITED" | "PROGRESS_COMMIT_FAILED") => {
                Reason::TemporaryNetworkFailure
            }
            Some("INVALID_CURSOR" | "STREAM_ID_MISMATCH" | "PROTOCOL_ERROR") => {
                Reason::InvalidConfiguration
            }
            Some(_) => Reason::Unknown,
            None if stream_halted => Reason::Unknown,
            None => Reason::Healthy,
        },
        (_, BindingStatus::Opening, _) => Reason::Opening,
        (_, BindingStatus::Degraded, _) => match row.failure_kind {
            Some(Failure::CursorExpired | Failure::CursorExpiredStopped) => Reason::CursorExpired,
            Some(Failure::InvalidConfiguration) => Reason::InvalidConfiguration,
            Some(Failure::CredentialsUnavailable) => Reason::CredentialsUnavailable,
            Some(Failure::TemporaryNetworkFailure) => Reason::TemporaryNetworkFailure,
            Some(Failure::UpstreamConflict) => Reason::UpstreamConflict,
            None => match source_error {
                Some("GET_UPDATES_CONFLICT") if !target_backpressure => Reason::UpstreamConflict,
                Some("AUTHENTICATION_FAILED" | "PERMISSION_DENIED") if !target_backpressure => {
                    Reason::CredentialsUnavailable
                }
                Some("UPSTREAM_UNAVAILABLE" | "RATE_LIMITED" | "PROGRESS_COMMIT_FAILED")
                    if !target_backpressure =>
                {
                    Reason::TemporaryNetworkFailure
                }
                Some("INVALID_CURSOR" | "STREAM_ID_MISMATCH" | "PROTOCOL_ERROR")
                    if !target_backpressure =>
                {
                    Reason::InvalidConfiguration
                }
                _ => Reason::Unknown,
            },
        },
        (_, BindingStatus::Paused, _) => Reason::Unknown,
    };

    let mut diagnosis = guidance(reason, row.status);
    if reason == Reason::CursorExpired {
        if row.failure_kind == Some(Failure::CursorExpired) {
            diagnosis.automatic_recovery = Recovery::Possible;
            diagnosis
                .next_step
                .insert_str(0, "The worker can open a fresh live baseline. ");
        } else {
            diagnosis
                .next_step
                .insert_str(0, "Automatic baseline recovery stopped. ");
        }
    } else if target_backpressure && row.status == BindingStatus::Degraded {
        diagnosis.automatic_recovery = Recovery::Possible;
        diagnosis.next_step = "This subscription's inbox quota is full; pending deliveries are queued in order and will resume automatically after unread entries are acknowledged.".into();
        diagnosis.rebuild_guidance = None;
    } else if source_error == Some("SOURCE_BACKPRESSURE")
        && matches!(row.status, BindingStatus::Active | BindingStatus::Degraded)
    {
        diagnosis.automatic_recovery = Recovery::Possible;
        diagnosis.next_step = "The exclusive event stream is paused under staging backpressure and will resume automatically once pending deliveries drain.".into();
        diagnosis.rebuild_guidance = None;
    } else if stream_halted && matches!(row.status, BindingStatus::Active | BindingStatus::Degraded)
    {
        diagnosis.automatic_recovery = Recovery::NotPossible;
        diagnosis.next_step = "The exclusive event stream halted after a non-retryable fault and is no longer collecting events. Inspect connector and stream status, resolve the fault, and reload or recreate the subscription.".into();
        diagnosis.rebuild_guidance = Some(REBUILD.into());
    }

    if reason == Reason::Healthy && gap_detected {
        diagnosis.next_step = "Collection is healthy. A previous gap remains; check the upstream source for missed events.".into();
    }

    McpSubscriptionDiagnosticItem {
        binding_id: row.binding_id,
        status: row.status,
        stop_reason: row.stop_reason,
        generation: row.generation,
        has_checkpoint,
        gap_detected,
        diagnosis,
    }
}

fn guidance(reason: Reason, status: BindingStatus) -> McpSubscriptionDiagnosis {
    let (recovery, next, rebuild) = match reason {
        Reason::Healthy => (Recovery::NotNeeded, "No action needed.", false),
        Reason::CursorExpired => (
            Recovery::NotPossible,
            "The stream cursor expired. Events in the gap may be missing; check upstream. Repeating sub add with the same arguments is idempotent. Assess the impact on history before any manual rebuild.",
            false,
        ),
        Reason::Opening => (Recovery::Possible, "Wait for the existing worker to open the subscription, then check status again.", false),
        Reason::RetiredOnTerminal => (
            Recovery::NotNeeded,
            "This subscription retired after receiving a terminal lifecycle event. No action needed.",
            false,
        ),
        Reason::Expired => (
            Recovery::NotNeeded,
            "This subscription expired after its configured TTL elapsed. No action needed.",
            false,
        ),
        Reason::AuthorizationRevoked => (
            Recovery::NotPossible,
            "This subscription stopped because the connector installation or event grant authorization is no longer valid. Check the connector installation, enabled state, and grant before recreating it if still needed.",
            true,
        ),
        Reason::Revoked => (
            Recovery::NotNeeded,
            "This subscription was explicitly removed. No action needed.",
            false,
        ),
        Reason::InvalidConfiguration => (
            Recovery::NotPossible,
            "Check the saved subscription and connector settings. Correct the settings first; recreate the subscription if the saved subscription itself is invalid.",
            true,
        ),
        Reason::MissingReference => (
            Recovery::NotPossible,
            "Check that the referenced connector still exists and is granted to the owner. Restore it or choose a replacement before manually recreating a stopped subscription.",
            true,
        ),
        Reason::CredentialsUnavailable => (
            Recovery::Possible,
            "Check or renew the connector's credentials. The existing worker can retry after usable credentials are restored; check status before rebuilding.",
            false,
        ),
        Reason::TemporaryNetworkFailure => (
            Recovery::Possible,
            "Wait for the existing retry and check status again; if it persists, check connectivity to the connector.",
            false,
        ),
        Reason::UpstreamConflict => (
            Recovery::Unknown,
            "Check the conflict in the upstream service. Do not discard the checkpoint or recreate the subscription until the upstream owner confirms the correct restart point.",
            true,
        ),
        Reason::Unknown if matches!(status, BindingStatus::Paused | BindingStatus::Revoked) => (
            Recovery::NotPossible,
            "This subscription is stopped. Check why it stopped and verify the connector and grant before recreating it if still needed.",
            true,
        ),
        Reason::Unknown => (
            Recovery::Unknown,
            "There is not enough structured evidence. Check connector settings and worker status before deciding whether to wait or rebuild.",
            false,
        ),
    };
    McpSubscriptionDiagnosis {
        reason_code: reason,
        automatic_recovery: recovery,
        next_step: next.into(),
        rebuild_guidance: rebuild.then(|| REBUILD.into()),
    }
}
