use super::{RuntimeError, RuntimeErrorDescriptor};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum IdleInputRecoveryPredicate {
    PredecessorMissing,
    PredecessorNotInterrupted,
    PredecessorAgentMismatch,
    PredecessorSourceMismatch,
    PredecessorBindingMismatch,
    ActivationMismatch,
    ReplaySourceMismatch,
    ReplayReasonMismatch,
    SourceAgentMismatch,
    ReplayMessageMismatch,
    OwnerMismatch,
    SourceTriggerMismatch,
    BatchAnchorMismatch,
    BatchIntegrityMismatch,
    AttachmentEvidenceMismatch,
}

impl IdleInputRecoveryPredicate {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::PredecessorMissing => "predecessor_missing",
            Self::PredecessorNotInterrupted => "predecessor_not_interrupted",
            Self::PredecessorAgentMismatch => "predecessor_agent_mismatch",
            Self::PredecessorSourceMismatch => "predecessor_source_mismatch",
            Self::PredecessorBindingMismatch => "predecessor_binding_mismatch",
            Self::ActivationMismatch => "activation_mismatch",
            Self::ReplaySourceMismatch => "replay_source_mismatch",
            Self::ReplayReasonMismatch => "replay_reason_mismatch",
            Self::SourceAgentMismatch => "source_agent_mismatch",
            Self::ReplayMessageMismatch => "replay_message_mismatch",
            Self::OwnerMismatch => "owner_mismatch",
            Self::SourceTriggerMismatch => "source_trigger_mismatch",
            Self::BatchAnchorMismatch => "batch_anchor_mismatch",
            Self::BatchIntegrityMismatch => "batch_integrity_mismatch",
            Self::AttachmentEvidenceMismatch => "attachment_evidence_mismatch",
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct IdleInputRecoveryRejection {
    pub(crate) predicate: IdleInputRecoveryPredicate,
    pub(crate) field: &'static str,
    error: RuntimeError,
}

impl IdleInputRecoveryRejection {
    pub(crate) fn new(predicate: IdleInputRecoveryPredicate, field: &'static str) -> Self {
        Self {
            predicate,
            field,
            error: RuntimeError::validation(
                format!("idle_input_recovery_{}", predicate.as_str()),
                "Idle input recovery was rejected; no recovered input was attached.",
            )
            .with_recovery_hint(
                "Recovery was rejected and is not retried automatically. Inspect the safe \
                 predicate and field metadata before using a supported recovery path.",
            )
            .with_safe_context("operation", "idle_input_recovery")
            .with_safe_context("stage", "attach")
            .with_safe_context("predicate", predicate.as_str())
            .with_safe_context("field", field)
            .with_safe_context("recovery_disposition", "rejected"),
        }
    }

    pub(crate) fn with_id(mut self, key: &'static str, value: Option<&str>) -> Self {
        if let Some(value) = value {
            self.error = self
                .error
                .with_safe_context(key, super::safe_runtime_evidence_id(value));
        }
        self
    }

    pub(crate) fn descriptor(&self) -> RuntimeErrorDescriptor {
        self.error.descriptor().clone()
    }
}

impl std::fmt::Display for IdleInputRecoveryRejection {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "Idle input recovery rejected: {} ({})",
            self.predicate.as_str(),
            self.field
        )
    }
}

impl std::error::Error for IdleInputRecoveryRejection {}

pub(crate) fn safe_recovery_id(value: &str) -> &str {
    let valid_plain = |value: &str| {
        ["msg_", "turn_", "attempt_", "act_"].iter().any(|prefix| {
            value.strip_prefix(prefix).is_some_and(|suffix| {
                (1..=64).contains(&suffix.len())
                    && suffix.bytes().all(|byte| byte.is_ascii_hexdigit())
            })
        })
    };
    let valid = valid_plain(value)
        || value
            .strip_prefix("activation:message:")
            .is_some_and(|rest| {
                let (message, generation) = rest
                    .split_once(":attempt:")
                    .map_or((rest, None), |(message, generation)| {
                        (message, Some(generation))
                    });
                message.starts_with("msg_")
                    && valid_plain(message)
                    && generation.is_none_or(|generation| {
                        !generation.is_empty()
                            && generation.len() <= 20
                            && generation.bytes().all(|byte| byte.is_ascii_digit())
                            && generation
                                .parse::<u64>()
                                .is_ok_and(|generation| generation > 0)
                    })
            });
    if valid {
        value
    } else {
        "redacted_invalid_id"
    }
}

#[cfg(holon_lib_test_shard = "d")]
#[cfg(test)]
mod tests;
