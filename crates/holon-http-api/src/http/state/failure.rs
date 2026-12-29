use super::*;
use crate::host::StateReadStage;
use crate::runtime::mutation_owner::MutationOwnerError;

/// Shared across requests. Never carry request metadata, error text or identities here.
#[derive(Clone, Copy, Debug)]
pub(in crate::http) struct StateDiagnostic {
    pub(in crate::http) stage: &'static str,
    pub(in crate::http) category: &'static str,
    pub(in crate::http) domain: RuntimeErrorDomain,
}

impl StateDiagnostic {
    pub(in crate::http) const GATE: Self = Self {
        stage: "gate",
        category: "gate",
        domain: RuntimeErrorDomain::Http,
    };
}

pub(super) fn read_failure(
    agent_id: &str,
    (stage, error): (StateReadStage, PublicAgentError),
) -> ProjectionFailure {
    let stage = match stage {
        StateReadStage::Lookup => "lookup",
        StateReadStage::Loaded => "loaded",
        StateReadStage::Cold => "cold",
        StateReadStage::ReadScope => "read_scope",
    };
    let (category, domain) = match error {
        PublicAgentError::Private { .. } | PublicAgentError::NotFound { .. } => {
            ("access", RuntimeErrorDomain::Policy)
        }
        PublicAgentError::Deleting { .. } | PublicAgentError::Deleted { .. } => {
            ("lifecycle", RuntimeErrorDomain::Runtime)
        }
        PublicAgentError::Runtime(ref e)
            if matches!(
                e.downcast_ref::<MutationOwnerError>(),
                Some(MutationOwnerError::NeedsReconcile(_))
            ) =>
        {
            ("reconciliation", RuntimeErrorDomain::Runtime)
        }
        PublicAgentError::Runtime(e) => return build_failure(stage, e),
        _ => ("unknown", RuntimeErrorDomain::Unknown),
    };
    ProjectionFailure::from(agent_read_access_error(
        agent_id,
        AgentReadSurface::State,
        error,
    ))
    .with_state_diagnostic(StateDiagnostic {
        stage,
        category,
        domain,
    })
}

pub(super) fn build_failure(stage: &'static str, error: anyhow::Error) -> ProjectionFailure {
    // Preserve the two special cases handled before the generic descriptor mapper.
    let (response, category, domain) = if error.is::<crate::host::AgentQuarantined>()
        || error.is::<holon_github::client::RateLimit>()
    {
        (
            error_response(error),
            "internal",
            RuntimeErrorDomain::Runtime,
        )
    } else {
        let mut descriptor = describe_runtime_error(&error);
        let domain = descriptor.domain;
        let category = match descriptor.code.as_str() {
            "runtime_db_busy" => "db_busy",
            "runtime_db_quarantined" => "db_protection",
            "runtime_error"
                if error.is::<serde_json::Error>()
                    || error.is::<std::collections::TryReserveError>() =>
            {
                "internal"
            }
            "runtime_error" => "unknown",
            _ => "internal",
        };
        let status = runtime_error_status(&descriptor);
        match descriptor.code.as_str() {
            "runtime_error" => {
                descriptor.operator_message = "unable to read agent state".into();
                descriptor.safe_context.clear();
                descriptor.recovery_hint = None;
            }
            "runtime_db_quarantined" => {
                // The descriptor's operator message can include sidecar paths and evidence.
                descriptor.operator_message = "runtime database is quarantined".into();
            }
            _ => {}
        }
        (
            http_error(status, HttpErrorEnvelope::from_descriptor(descriptor)),
            category,
            domain,
        )
    };
    ProjectionFailure::from(response).with_state_diagnostic(StateDiagnostic {
        stage,
        category,
        domain,
    })
}
