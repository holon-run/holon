use std::collections::{BTreeMap, BTreeSet};

use anyhow::Error as AnyhowError;
pub use holon_domain::{
    sanitize_runtime_error_text, RuntimeErrorContext, RuntimeErrorDescriptor, RuntimeErrorDomain,
};

use crate::{
    provider::{provider_attempt_timeline, provider_transport_diagnostics, ProviderTransportError},
    runtime_db::{
        PersistenceCertainty, PersistenceFailure, RuntimeDbProtectionError,
        RuntimeDbRetryableError, RuntimeStateTransitionConflict,
    },
    tool::ToolError,
};

const SOURCE_CHAIN_MAX_ENTRIES: usize = 8;

mod idle_input_recovery;
#[cfg(all(test, holon_lib_test_shard = "d"))]
mod message_busy_tests;
mod round_limit;
/// A retryable transient storage-busy failure (`runtime_db_busy`): a
/// rolled-back definitely-not-committed SQLITE_BUSY/LOCKED condition that a
/// bounded caller-side retry can safely absorb.
pub(crate) fn is_retryable_storage_busy(error: &AnyhowError) -> bool {
    if crate::runtime_db::persistence::persistence_certainty(error)
        == Some(PersistenceCertainty::Indeterminate)
    {
        return false;
    }
    error.chain().any(|source| {
        source.downcast_ref::<RuntimeDbRetryableError>().is_some()
            || source
                .downcast_ref::<rusqlite::Error>()
                .is_some_and(crate::runtime_db::connection::is_sqlite_locked)
    })
}

/// Bounded exponential-backoff policy shared by the task-preparation commit
/// loop and the context-preparation settlement path. Three attempts total,
/// doubling delays capped at `MAX_DELAY`; the initial delay is small enough
/// that an exhausted loop still fails fast.
pub(crate) struct StorageBusyRetry {
    attempts: u8,
    delay: std::time::Duration,
}

impl StorageBusyRetry {
    pub(crate) const MAX_ATTEMPTS: u8 = 3;
    const INITIAL_DELAY: std::time::Duration = std::time::Duration::from_millis(50);
    const MAX_DELAY: std::time::Duration = std::time::Duration::from_millis(400);

    pub(crate) fn new() -> Self {
        Self {
            attempts: 0,
            delay: Self::INITIAL_DELAY,
        }
    }

    /// Record one attempted execution and report whether a retryable error
    /// still leaves budget for another attempt.
    pub(crate) fn record_attempt_and_should_retry(&mut self, error: &AnyhowError) -> bool {
        self.attempts += 1;
        self.attempts < Self::MAX_ATTEMPTS && is_retryable_storage_busy(error)
    }

    /// Consume the next backoff delay, doubling it for the following retry.
    pub(crate) fn next_backoff(&mut self) -> std::time::Duration {
        let delay = self.delay;
        self.delay = delay.saturating_mul(2).min(Self::MAX_DELAY);
        delay
    }

    pub(crate) fn attempts(&self) -> u8 {
        self.attempts
    }
}

impl Default for StorageBusyRetry {
    fn default() -> Self {
        Self::new()
    }
}
pub(crate) use idle_input_recovery::safe_recovery_id as safe_runtime_evidence_id;
pub(crate) use idle_input_recovery::{IdleInputRecoveryPredicate, IdleInputRecoveryRejection};
pub(crate) use round_limit::{
    ProviderRoundLimitExceeded, ProviderRoundLimitQuota, PROVIDER_ROUND_LIMIT_EXCEEDED_CODE,
};

#[derive(Debug, Clone)]
pub struct RuntimeError {
    descriptor: RuntimeErrorDescriptor,
}

impl RuntimeError {
    pub fn new(
        domain: RuntimeErrorDomain,
        code: impl Into<String>,
        operator_message: impl Into<String>,
    ) -> Self {
        Self {
            descriptor: RuntimeErrorDescriptor {
                domain,
                code: code.into(),
                retryable: false,
                operator_message: sanitize_runtime_error_text(&operator_message.into()),
                recovery_hint: None,
                safe_context: BTreeMap::new(),
                source_chain: Vec::new(),
            },
        }
    }

    pub fn not_found(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::new(RuntimeErrorDomain::NotFound, code, message)
    }

    pub fn validation(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::new(RuntimeErrorDomain::Validation, code, message)
    }

    pub fn policy(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::new(RuntimeErrorDomain::Policy, code, message)
    }

    pub fn conflict(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::new(RuntimeErrorDomain::Conflict, code, message)
    }

    pub fn with_retryable(mut self, retryable: bool) -> Self {
        self.descriptor.retryable = retryable;
        self
    }

    pub fn with_recovery_hint(mut self, hint: impl Into<String>) -> Self {
        self.descriptor.recovery_hint = Some(sanitize_runtime_error_text(&hint.into()));
        self
    }

    pub fn with_safe_context(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        let key = key.into();
        if is_safe_context_key(&key) {
            self.descriptor
                .safe_context
                .insert(key, sanitize_runtime_error_text(&value.into()));
        }
        self
    }

    pub fn descriptor(&self) -> &RuntimeErrorDescriptor {
        &self.descriptor
    }
}

impl std::fmt::Display for RuntimeError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.descriptor.operator_message)
    }
}

impl std::error::Error for RuntimeError {}

pub(crate) const TOOL_RESULT_SETTLEMENT_PENDING: &str = "tool_result_settlement_pending";

pub(crate) fn describe_message_error(error: &AnyhowError) -> RuntimeErrorDescriptor {
    let mut descriptor = describe_runtime_error(error);
    if descriptor.domain == RuntimeErrorDomain::Storage
        && matches!(
            descriptor.code.as_str(),
            "runtime_db_busy" | "runtime_db_locked" | "runtime_db_outcome_unknown"
        )
    {
        // Only static storage labels, result codes, and outcome facts cross
        // into message audit / failure artifacts, never raw SQLite or wrapper text.
        descriptor.source_chain.clear();
        if descriptor.safe_context.contains_key("missing_evidence") {
            descriptor
                .safe_context
                .insert("call_site".into(), "message_processing".into());
        }
        descriptor.recovery_hint = Some(
            "Check the original receipt, tool executions and external effects; do not resend without confirmation"
                .into(),
        );
    }
    descriptor
}

pub fn describe_runtime_error(error: &AnyhowError) -> RuntimeErrorDescriptor {
    if let Some(committed) = error.chain().find_map(|source| {
        source.downcast_ref::<crate::runtime::state_mutation::committed_publication::CommittedPublicationRequiresPreparation>()
    }) {
        let mut safe_context = BTreeMap::from([
            (
                "commit_certainty".to_string(),
                committed.commit_certainty.as_str().to_string(),
            ),
            ("phase".to_string(), committed.phase.as_str().to_string()),
            ("domains".to_string(), committed.domains_csv()),
            (
                "rebuild_attempts".to_string(),
                committed.rebuild_attempts.to_string(),
            ),
            (
                "rebuild_outcome".to_string(),
                committed.rebuild_outcome.as_str().to_string(),
            ),
            (
                "obligations_preserved".to_string(),
                committed.obligations_preserved.to_string(),
            ),
        ]);
        if let Some(unsafe_reason) = committed.unsafe_reason {
            safe_context.insert(
                "hard_error_reason".to_string(),
                unsafe_reason.as_str().to_string(),
            );
        }
        return RuntimeErrorDescriptor {
            domain: RuntimeErrorDomain::Storage,
            code: "committed_publication_requires_preparation".to_string(),
            retryable: false,
            operator_message: "runtime mutation committed; input publication requires preparation"
                .to_string(),
            recovery_hint: Some(
                "Inspect the quarantined agent diagnostics and run an explicit same-incarnation quarantine retry once derived domains can be prepared from authoritative storage"
                    .to_string(),
            ),
            safe_context,
            source_chain: committed
                .reason_chain
                .iter()
                .map(|code| (*code).to_owned())
                .collect(),
        };
    }
    if let Some(rejection) = error.downcast_ref::<IdleInputRecoveryRejection>() {
        // Do not copy outer error contexts that may contain rejected evidence.
        return rejection.descriptor();
    }
    if let Some(missing) = error.chain().find_map(|source| {
        source.downcast_ref::<crate::runtime::resident_input_evidence::InputEvidenceReadError>()
    }) {
        if let crate::runtime::resident_input_evidence::InputEvidenceReadError::MissingMandatory(
            key,
        ) = missing
        {
            if key.family
                == crate::runtime::resident_input_evidence::InputEvidenceFamily::ToolExecution
            {
                return RuntimeErrorDescriptor {
                    domain: RuntimeErrorDomain::Storage,
                    code: "input_evidence_tool_execution_missing".to_string(),
                    retryable: false,
                    operator_message: format!(
                        "mandatory input evidence is missing: tool_execution:{}",
                        sanitize_runtime_error_text(&key.id)
                    ),
                    recovery_hint: Some(
                        "Inspect the retention/snapshot tombstone chain and quarantine the affected queue entry; do not retry the same input automatically"
                            .to_string(),
                    ),
                    safe_context: BTreeMap::from([(
                        "tool_execution_id".to_string(),
                        sanitize_runtime_error_text(&key.id),
                    )]),
                    source_chain: Vec::new(),
                };
            }
        }
    }
    if let Some(rejection) = error.downcast_ref::<ProviderRoundLimitExceeded>() {
        // Only the typed enum and bounded numeric evidence are safe here;
        // the rejected response itself must not be echoed anywhere.
        let safe_context = BTreeMap::from([
            ("stage".to_string(), "provider_round_admission".to_string()),
            ("quota".to_string(), rejection.quota.as_str().to_string()),
            ("limit".to_string(), rejection.limit.to_string()),
            ("observed".to_string(), rejection.observed.to_string()),
            (
                "count_complete".to_string(),
                (!rejection.count_is_lower_bound).to_string(),
            ),
            ("round".to_string(), rejection.round.to_string()),
            (
                "managed_tool_calls".to_string(),
                rejection.managed_tool_calls.to_string(),
            ),
        ]);
        return RuntimeErrorDescriptor {
            domain: RuntimeErrorDomain::Provider,
            code: PROVIDER_ROUND_LIMIT_EXCEEDED_CODE.to_string(),
            retryable: false,
            operator_message: sanitize_runtime_error_text(&rejection.to_string()),
            recovery_hint: Some(sanitize_runtime_error_text(
                "reduce the number or size of tool calls in a single response; the limits are fixed defaults",
            )),
            safe_context,
            source_chain: Vec::new(),
        };
    }
    if let Some(crate::context::ContextPlanningError::PinnedMinimumOverBudget {
        budget_estimated_tokens,
        pinned_minimum_estimated_tokens,
    }) = error.downcast_ref::<crate::context::ContextPlanningError>()
    {
        // Only typed numeric evidence is safe here; outer contexts may contain input text.
        let mut safe_context = BTreeMap::from([
            ("phase".into(), "context_build".into()),
            (
                "recovery_disposition".into(),
                "stop_until_input_change".into(),
            ),
            (
                "effective_budget_estimated_tokens".into(),
                budget_estimated_tokens.to_string(),
            ),
            (
                "pinned_minimum_estimated_tokens".into(),
                pinned_minimum_estimated_tokens.to_string(),
            ),
            (
                "deficit_estimated_tokens".into(),
                pinned_minimum_estimated_tokens
                    .saturating_sub(*budget_estimated_tokens)
                    .to_string(),
            ),
        ]);
        if let Some(budget) = error.downcast_ref::<crate::prompt::ContextBuildBudget>() {
            safe_context.insert(
                "configured_budget_estimated_tokens".into(),
                budget.configured_estimated_tokens.to_string(),
            );
            safe_context.insert(
                "runtime_time_reserved_tokens".into(),
                budget.runtime_time_reserved_tokens.to_string(),
            );
        }
        return RuntimeErrorDescriptor {
            domain: RuntimeErrorDomain::Validation,
            code: "context_pinned_minimum_over_budget".into(),
            retryable: false,
            operator_message: format!(
                "context pinned minimum exceeds budget: budget={budget_estimated_tokens}, pinned_minimum={pinned_minimum_estimated_tokens}"
            ),
            recovery_hint: Some(
                "Split new input or adjust the configured context budget within the model window; retry only after the input or budget changes. Provider fallback cannot fix this local planning failure."
                    .into(),
            ),
            safe_context,
            source_chain: Vec::new(),
        };
    }
    let source_chain = collect_runtime_error_source_chain(error);

    if let Some(report) = error
        .downcast_ref::<RuntimeError>()
        .filter(|report| report.descriptor().code == TOOL_RESULT_SETTLEMENT_PENDING)
    {
        let mut descriptor = report.descriptor().clone();
        descriptor.source_chain = source_chain;
        return descriptor;
    }

    // Transaction certainty wins over retryable domain errors retained underneath it.
    let nested_persistence_failure = holon_storage::persistence::persistence_failure(error);
    if let Some(failure) = nested_persistence_failure
        .filter(|failure| failure.certainty() == PersistenceCertainty::Indeterminate)
    {
        let phase = failure.phase().as_str();
        let mut safe_context = BTreeMap::from([
            ("certainty".into(), "indeterminate".into()),
            ("phase".into(), phase.into()),
        ]);
        safe_context.extend(runtime_db_failure_context(error));
        if let Some(db_error) = holon_storage::persistence::retryable_db_error(error) {
            safe_context
                .entry("operation".into())
                .or_insert_with(|| db_error.operation().to_string());
        }
        return RuntimeErrorDescriptor {
            domain: RuntimeErrorDomain::Storage,
            code: "runtime_db_outcome_unknown".into(),
            retryable: false,
            operator_message: "runtime database operation outcome is unknown".into(),
            recovery_hint: Some(
                "reconcile the original operation's durable outcome before submitting it again"
                    .into(),
            ),
            safe_context,
            source_chain,
        };
    }

    if let Some(post_commit) = error
        .chain()
        .find_map(|source| source.downcast_ref::<crate::runtime::StateMutationPostCommitError>())
    {
        let mut safe_context = BTreeMap::from([
            (
                "commit_state".into(),
                post_commit.commit_certainty.as_str().into(),
            ),
            ("stage".into(), post_commit.phase.as_str().into()),
            ("agent_id".into(), post_commit.scope.agent_id.clone()),
            (
                "identity_incarnation".into(),
                post_commit.scope.identity_incarnation.to_string(),
            ),
            (
                "recoverable".into(),
                post_commit.recoverable_derived_publication.to_string(),
            ),
        ]);
        if !post_commit.failed_domains.is_empty() {
            let domains = post_commit
                .failed_domains
                .iter()
                .map(|domain| domain.as_str())
                .collect::<Vec<_>>()
                .join(",");
            safe_context.insert("failed_domains".into(), domains);
        }
        if let Some(receipt) = post_commit.delivery_receipt.as_ref() {
            safe_context.insert("delivery_id".into(), receipt.delivery_id.clone());
            if let Some(message_id) = receipt.message_id.as_ref() {
                safe_context.insert("message_id".into(), message_id.clone());
            }
        }
        let (code, operator_message) =
            if post_commit.invariant_violated || post_commit.cross_scope_detected {
                (
                    "runtime_invariant_violation",
                    "runtime mutation committed but invariant verification failed",
                )
            } else {
                (
                    "runtime_post_commit_publication_failed",
                    "runtime mutation committed but derived publication failed",
                )
            };
        return RuntimeErrorDescriptor {
            domain: RuntimeErrorDomain::Runtime,
            code: code.into(),
            retryable: false,
            operator_message: operator_message.into(),
            recovery_hint: Some(
                "do not blindly retry; inspect durable receipt and reconcile derived projections"
                    .into(),
            ),
            safe_context,
            source_chain: Vec::new(),
        };
    }

    if let Some(unknown) = error.chain().find_map(|source| {
        source.downcast_ref::<crate::runtime::StateMutationReconcileUnknownError>()
    }) {
        let safe_context = BTreeMap::from([
            ("commit_state".into(), "unknown".into()),
            ("stage".into(), "prior_reconciliation".into()),
            ("agent_id".into(), unknown.key.agent_id.clone()),
            (
                "identity_incarnation".into(),
                unknown.key.identity_incarnation.to_string(),
            ),
        ]);
        return RuntimeErrorDescriptor {
            domain: RuntimeErrorDomain::Runtime,
            code: "runtime_commit_outcome_unknown".into(),
            retryable: false,
            operator_message: "prior runtime mutation commit outcome is unknown".into(),
            recovery_hint: Some(
                "reconcile durable state before retrying; do not blindly resubmit".into(),
            ),
            safe_context,
            source_chain: Vec::new(),
        };
    }

    if let Some(retired) = error
        .chain()
        .find_map(|source| source.downcast_ref::<crate::runtime::RuntimeMutationIdentityRetired>())
    {
        let safe_context = BTreeMap::from([
            ("agent_id".into(), retired.agent_id.clone()),
            ("commit_state".into(), "definitely_not_committed".into()),
        ]);
        return RuntimeErrorDescriptor {
            domain: RuntimeErrorDomain::Conflict,
            code: "agent_incarnation_mismatch".into(),
            retryable: false,
            operator_message: "target agent identity changed; reload the conversation".into(),
            recovery_hint: Some("reload agent identity before retrying".into()),
            safe_context,
            source_chain: Vec::new(),
        };
    }

    if let Some(tool_error) = error.downcast_ref::<ToolError>() {
        return descriptor_from_tool_error(tool_error, source_chain);
    }

    if let Some(runtime_error) = error.downcast_ref::<RuntimeError>().or_else(|| {
        error
            .chain()
            .find_map(|source| source.downcast_ref::<RuntimeError>())
    }) {
        let mut descriptor = runtime_error.descriptor().clone();
        descriptor.source_chain = merge_source_chains(descriptor.source_chain, source_chain);
        return descriptor;
    }

    if let Some(tool_error) = error
        .chain()
        .find_map(|source| source.downcast_ref::<ToolError>())
    {
        return descriptor_from_tool_error(tool_error, source_chain);
    }

    if let Some(archive_error) =
        error.downcast_ref::<crate::skills::RemoteSkillArchiveFetchFailed>()
    {
        return RuntimeErrorDescriptor {
            domain: RuntimeErrorDomain::Io,
            code: "remote_skill_archive_fetch_failed".into(),
            retryable: archive_error.retryable(),
            operator_message: archive_error.to_string(),
            recovery_hint: Some(archive_error.recovery_hint().into()),
            safe_context: BTreeMap::from([("package".into(), archive_error.package.clone())]),
            source_chain,
        };
    }

    if let Some(provider_error) = error
        .chain()
        .find_map(|source| source.downcast_ref::<ProviderTransportError>())
    {
        let diagnostics = provider_transport_diagnostics(error);
        let provider_chain = diagnostics
            .map(|diagnostics| diagnostics.source_chain.clone())
            .unwrap_or_default();
        let kind = provider_error.classification.kind.as_str();
        let code = provider_error.code.as_deref().unwrap_or(kind);
        let retryable = provider_error.classification.disposition.as_str() == "retryable";
        let mut safe_context = BTreeMap::new();
        if let Some(status) = provider_error.status {
            safe_context.insert("status".into(), status.to_string());
        }
        if provider_error.code.is_some() && code != kind {
            safe_context.insert("cause_code".into(), code.to_string());
        }
        for (key, value) in &provider_error.details {
            if is_safe_context_key(key) {
                safe_context.insert(key.clone(), sanitize_runtime_error_text(value));
            }
        }
        if let Some(diagnostics) = diagnostics {
            insert_optional_context(
                &mut safe_context,
                "provider",
                diagnostics.provider.as_deref(),
            );
            insert_optional_context(
                &mut safe_context,
                "model_ref",
                diagnostics.model_ref.as_deref(),
            );
            insert_optional_context(&mut safe_context, "stage", Some(&diagnostics.stage));
        }
        if let Some(attempt) =
            provider_attempt_timeline(error).and_then(|timeline| timeline.attempts.last())
        {
            safe_context
                .entry("provider".into())
                .or_insert_with(|| sanitize_runtime_error_text(&attempt.provider));
            safe_context
                .entry("model_ref".into())
                .or_insert_with(|| sanitize_runtime_error_text(&attempt.model_ref));
        }
        return RuntimeErrorDescriptor {
            domain: RuntimeErrorDomain::Provider,
            code: code.to_string(),
            retryable,
            operator_message: provider_operator_message(
                kind,
                Some(code),
                diagnostics,
                &safe_context,
            ),
            recovery_hint: provider_recovery_hint(kind, diagnostics),
            safe_context,
            source_chain: merge_source_chains(provider_chain, source_chain),
        };
    }

    if let Some(conflict) = error
        .chain()
        .find_map(|source| source.downcast_ref::<RuntimeStateTransitionConflict>())
    {
        let mut safe_context = BTreeMap::from([
            ("record_type".into(), conflict.domain().to_string()),
            ("record_id".into(), conflict.record_id().to_string()),
            (
                "existing_status".into(),
                conflict.existing_status().to_string(),
            ),
            (
                "incoming_status".into(),
                conflict.incoming_status().to_string(),
            ),
        ]);
        if let Some(revision) = conflict.expected_revision() {
            safe_context.insert("expected_revision".into(), revision.to_string());
        }
        if let Some(revision) = conflict.actual_revision() {
            safe_context.insert("actual_revision".into(), revision.to_string());
        }
        return RuntimeErrorDescriptor {
            domain: RuntimeErrorDomain::Conflict,
            code: conflict.code().to_string(),
            retryable: conflict.retryable(),
            operator_message: sanitize_runtime_error_text(&conflict.to_string()),
            recovery_hint: conflict
                .retryable()
                .then(|| "retry with fresh state".into()),
            safe_context,
            source_chain,
        };
    }

    if let Some(db_error) = error
        .chain()
        .find_map(|source| source.downcast_ref::<RuntimeDbProtectionError>())
    {
        return RuntimeErrorDescriptor {
            domain: RuntimeErrorDomain::Storage,
            code: "runtime_db_quarantined".into(),
            retryable: false,
            operator_message: sanitize_runtime_error_text(&db_error.to_string()),
            recovery_hint: Some(
                "preserve the runtime database sidecars and open-FD evidence, then restart or perform offline recovery"
                    .into(),
            ),
            safe_context: BTreeMap::from([(
                "protection_state".into(),
                "quarantined".into(),
            )]),
            source_chain: vec![sanitize_runtime_error_text(db_error.evidence())],
        };
    }

    if let Some(db_error) = holon_storage::persistence::retryable_db_error(error) {
        let source_chain = vec![format!(
            "runtime database operation {} is temporarily unavailable",
            db_error.operation()
        )];
        let mut safe_context = runtime_db_failure_context(error);
        safe_context
            .entry("operation".into())
            .or_insert_with(|| db_error.operation().to_string());
        // Retryable busy is classified only after a confirmed rollback, so
        // the transaction certainty defaults to definitely_not_committed.
        safe_context
            .entry("phase".into())
            .or_insert_with(|| "unknown".into());
        safe_context
            .entry("persistence_certainty".into())
            .or_insert_with(|| "definitely_not_committed".into());
        return RuntimeErrorDescriptor {
            domain: RuntimeErrorDomain::Storage,
            code: "runtime_db_busy".into(),
            retryable: true,
            operator_message: format!(
                "runtime database operation {} is temporarily unavailable",
                db_error.operation()
            ),
            recovery_hint: Some("retry the operation".into()),
            safe_context,
            source_chain,
        };
    }

    if let Some(owner_error) = error.chain().find_map(|source| {
        source.downcast_ref::<crate::runtime::mutation_owner::MutationOwnerError>()
    }) {
        use crate::runtime::mutation_owner::MutationOwnerError;
        return match owner_error {
            MutationOwnerError::Busy => RuntimeErrorDescriptor {
                domain: RuntimeErrorDomain::Conflict,
                code: "agent_mutation_busy".into(),
                retryable: true,
                operator_message: "target agent mutation owner is temporarily busy".into(),
                recovery_hint: Some("retry the request".into()),
                safe_context: BTreeMap::from([(
                    "commit_state".into(),
                    "definitely_not_committed".into(),
                )]),
                source_chain: Vec::new(),
            },
            MutationOwnerError::Replaced => RuntimeErrorDescriptor {
                domain: RuntimeErrorDomain::Conflict,
                code: "agent_mutation_owner_replaced".into(),
                retryable: true,
                operator_message: "target agent mutation owner was replaced".into(),
                recovery_hint: Some("retry the request".into()),
                safe_context: BTreeMap::from([(
                    "commit_state".into(),
                    "definitely_not_committed".into(),
                )]),
                source_chain: Vec::new(),
            },
            MutationOwnerError::NeedsReconcile(key) => RuntimeErrorDescriptor {
                domain: RuntimeErrorDomain::Runtime,
                code: "agent_reconciliation_pending".into(),
                retryable: true,
                operator_message: "target agent is awaiting reconciliation of a prior mutation"
                    .into(),
                recovery_hint: Some("retry after reconciliation completes".into()),
                safe_context: BTreeMap::from([
                    ("agent_id".into(), key.agent_id.clone()),
                    (
                        "identity_incarnation".into(),
                        key.identity_incarnation.to_string(),
                    ),
                    ("commit_state".into(), "definitely_not_committed".into()),
                ]),
                source_chain: Vec::new(),
            },
            MutationOwnerError::TicketMismatch => RuntimeErrorDescriptor {
                domain: RuntimeErrorDomain::Runtime,
                code: "runtime_invariant_violation".into(),
                retryable: false,
                operator_message: "agent mutation publication ticket mismatch".into(),
                recovery_hint: Some("do not blindly retry; inspect agent state and recover".into()),
                safe_context: BTreeMap::from([("commit_state".into(), "unknown".into())]),
                source_chain: Vec::new(),
            },
        };
    }

    if error.chain().any(|source| {
        source
            .downcast_ref::<rusqlite::Error>()
            .is_some_and(crate::runtime_db::connection::is_sqlite_locked)
    }) {
        let retryable = crate::runtime_db::persistence_certainty(error)
            == Some(PersistenceCertainty::DefinitelyNotCommitted);
        let mut locked_safe_context = runtime_db_failure_context(error);
        locked_safe_context
            .entry("operation".into())
            .or_insert_with(|| "unknown".into());
        locked_safe_context
            .entry("phase".into())
            .or_insert_with(|| "unknown".into());
        locked_safe_context
            .entry("persistence_certainty".into())
            .or_insert_with(|| {
                if retryable {
                    "definitely_not_committed".into()
                } else {
                    "indeterminate".into()
                }
            });
        return RuntimeErrorDescriptor {
            domain: RuntimeErrorDomain::Storage,
            code: if retryable {
                "runtime_db_busy"
            } else {
                "runtime_db_locked"
            }
            .into(),
            retryable,
            operator_message: "runtime database is locked".into(),
            recovery_hint: Some(
                if retryable {
                    "retry the operation after the confirmed rollback"
                } else {
                    "inspect the original operation's transaction outcome before retrying"
                }
                .into(),
            ),
            safe_context: locked_safe_context,
            source_chain,
        };
    }

    if error
        .chain()
        .any(|source| is_wait_owner_uniqueness_violation(source))
    {
        return RuntimeErrorDescriptor {
            domain: RuntimeErrorDomain::Storage,
            code: "wait_condition_owner_conflict".into(),
            retryable: true,
            operator_message:
                "wait condition registration conflicted with an unresolved wait for the same owner"
                    .into(),
            recovery_hint: Some(
                "bounded restart; the next wait registration converges the stale unresolved row"
                    .into(),
            ),
            safe_context: BTreeMap::new(),
            source_chain,
        };
    }

    let resource_conflict = error
        .chain()
        .find_map(|source| {
            source.downcast_ref::<crate::runtime::resource_observation::ResourceObservationError>()
        })
        .filter(|error| error.is_preparation_conflict())
        .map(ToString::to_string)
        .or_else(|| {
            error
                .downcast_ref::<crate::host::context_resources::ContextResourceWritersActive>()
                .map(ToString::to_string)
        });
    if let Some(conflict) = resource_conflict {
        return RuntimeErrorDescriptor {
            domain: RuntimeErrorDomain::Conflict,
            code: "context_resource_changed".into(),
            retryable: true,
            operator_message: conflict,
            recovery_hint: Some("prepare Context again from current resources; the host may rebuild a failed runtime loop".into()),
            safe_context: BTreeMap::new(),
            source_chain,
        };
    }

    let chain_certainty = nested_persistence_failure.map(PersistenceFailure::certainty);
    let canonical_drift_retryable = chain_certainty != Some(PersistenceCertainty::Indeterminate);

    if let Some(task_error) = error.chain().find_map(|source| {
        source.downcast_ref::<crate::runtime_db::task_snapshot::TaskSnapshotError>()
    }) {
        match task_error {
            crate::runtime_db::task_snapshot::TaskSnapshotError::CanonicalChanged(key) => {
                let mut safe_context = runtime_db_failure_context(error);
                safe_context.insert("task_family".into(), format!("{:?}", key.family));
                safe_context.insert("record_id".into(), key.id.clone());
                return RuntimeErrorDescriptor {
                    domain: RuntimeErrorDomain::Task,
                    code: "task_canonical_changed".into(),
                    retryable: canonical_drift_retryable,
                    operator_message: sanitize_runtime_error_text(&task_error.to_string()),
                    recovery_hint: Some(
                        "reload the Task domain from canonical storage and retry".into(),
                    ),
                    safe_context,
                    source_chain,
                };
            }
            crate::runtime_db::task_snapshot::TaskSnapshotError::RevisionMismatch {
                expected,
                actual,
            } => {
                let mut safe_context = runtime_db_failure_context(error);
                safe_context.insert("expected_revision".into(), expected.to_string());
                if let Some(actual) = actual {
                    safe_context.insert("actual_revision".into(), actual.to_string());
                }
                return RuntimeErrorDescriptor {
                    domain: RuntimeErrorDomain::Task,
                    code: "task_revision_mismatch".into(),
                    retryable: canonical_drift_retryable,
                    operator_message: sanitize_runtime_error_text(&task_error.to_string()),
                    recovery_hint: Some(
                        "reload the Task domain from canonical storage and retry".into(),
                    ),
                    safe_context,
                    source_chain,
                };
            }
            _ => {}
        }
    }

    if let Some(work_error) = error.chain().find_map(|source| {
        source.downcast_ref::<crate::runtime_db::work_snapshot::WorkSnapshotError>()
    }) {
        match work_error {
            crate::runtime_db::work_snapshot::WorkSnapshotError::CanonicalChanged {
                key,
                record,
                ..
            } => {
                let mut safe_context = runtime_db_failure_context(error);
                safe_context.insert("work_family".into(), format!("{:?}", key.family));
                safe_context.insert("record_id".into(), record.clone());
                return RuntimeErrorDescriptor {
                    domain: RuntimeErrorDomain::Conflict,
                    code: "work_canonical_changed".into(),
                    retryable: canonical_drift_retryable,
                    operator_message: sanitize_runtime_error_text(&work_error.to_string()),
                    recovery_hint: Some(
                        "reload the Work domain from canonical storage and retry".into(),
                    ),
                    safe_context,
                    source_chain,
                };
            }
            crate::runtime_db::work_snapshot::WorkSnapshotError::RevisionMismatch {
                expected,
                actual,
            } => {
                let mut safe_context = runtime_db_failure_context(error);
                safe_context.insert("expected_revision".into(), expected.to_string());
                safe_context.insert("actual_revision".into(), actual.to_string());
                return RuntimeErrorDescriptor {
                    domain: RuntimeErrorDomain::Conflict,
                    code: "work_revision_mismatch".into(),
                    retryable: canonical_drift_retryable,
                    operator_message: sanitize_runtime_error_text(&work_error.to_string()),
                    recovery_hint: Some(
                        "reload the Work domain from canonical storage and retry".into(),
                    ),
                    safe_context,
                    source_chain,
                };
            }
            _ => {}
        }
    }

    if let Some(scheduling_error) = error.chain().find_map(|source| {
        source.downcast_ref::<crate::runtime_db::scheduling_snapshot::SchedulingSnapshotError>()
    }) {
        match scheduling_error {
            crate::runtime_db::scheduling_snapshot::SchedulingSnapshotError::CanonicalChanged(
                key,
            ) => {
                let mut safe_context = runtime_db_failure_context(error);
                safe_context.insert("scheduling_family".into(), format!("{:?}", key.family));
                safe_context.insert("record_id".into(), key.id.clone());
                return RuntimeErrorDescriptor {
                    domain: RuntimeErrorDomain::Conflict,
                    code: "scheduling_canonical_changed".into(),
                    retryable: canonical_drift_retryable,
                    operator_message: sanitize_runtime_error_text(&scheduling_error.to_string()),
                    recovery_hint: Some(
                        "reload the Scheduling domain from canonical storage and retry".into(),
                    ),
                    safe_context,
                    source_chain,
                };
            }
            crate::runtime_db::scheduling_snapshot::SchedulingSnapshotError::RevisionMismatch {
                expected,
                actual,
            } => {
                let mut safe_context = runtime_db_failure_context(error);
                safe_context.insert("expected_revision".into(), expected.to_string());
                if let Some(actual) = actual {
                    safe_context.insert("actual_revision".into(), actual.to_string());
                }
                return RuntimeErrorDescriptor {
                    domain: RuntimeErrorDomain::Conflict,
                    code: "scheduling_revision_mismatch".into(),
                    retryable: canonical_drift_retryable,
                    operator_message: sanitize_runtime_error_text(&scheduling_error.to_string()),
                    recovery_hint: Some(
                        "reload the Scheduling domain from canonical storage and retry".into(),
                    ),
                    safe_context,
                    source_chain,
                };
            }
            _ => {}
        }
    }

    if let Some(io_error) = error
        .chain()
        .find_map(|source| source.downcast_ref::<std::io::Error>())
    {
        let mut safe_context = BTreeMap::new();
        if let Some(code) = io_error.raw_os_error() {
            safe_context.insert("os_error".into(), code.to_string());
        }
        safe_context.insert("io_kind".into(), format!("{:?}", io_error.kind()));
        return RuntimeErrorDescriptor {
            domain: RuntimeErrorDomain::Io,
            code: "io_error".into(),
            retryable: matches!(
                io_error.kind(),
                std::io::ErrorKind::Interrupted
                    | std::io::ErrorKind::TimedOut
                    | std::io::ErrorKind::WouldBlock
            ),
            operator_message: "I/O operation failed".into(),
            recovery_hint: None,
            safe_context,
            source_chain,
        };
    }

    if let Some(attempt) =
        provider_attempt_timeline(error).and_then(|timeline| timeline.attempts.last())
    {
        let kind = attempt.failure_kind.as_deref().unwrap_or("unknown");
        let retryable = attempt.disposition.as_deref() == Some("retryable");
        let mut safe_context = BTreeMap::from([
            ("provider".into(), attempt.provider.clone()),
            ("model_ref".into(), attempt.model_ref.clone()),
        ]);
        if let Some(diagnostics) = attempt.transport_diagnostics.as_ref() {
            safe_context.insert("stage".into(), diagnostics.stage.clone());
            if let Some(status) = diagnostics.status {
                safe_context.insert("status".into(), status.to_string());
            }
        }
        let provider_chain = attempt
            .transport_diagnostics
            .as_ref()
            .map(|diagnostics| diagnostics.source_chain.clone())
            .unwrap_or_default();
        return RuntimeErrorDescriptor {
            domain: RuntimeErrorDomain::Provider,
            code: kind.to_string(),
            retryable,
            operator_message: provider_operator_message(
                kind,
                None,
                attempt.transport_diagnostics.as_ref(),
                &safe_context,
            ),
            recovery_hint: provider_recovery_hint(kind, attempt.transport_diagnostics.as_ref()),
            safe_context,
            source_chain: merge_source_chains(provider_chain, source_chain),
        };
    }

    RuntimeErrorDescriptor {
        domain: RuntimeErrorDomain::Unknown,
        code: "runtime_error".into(),
        retryable: false,
        operator_message: sanitize_runtime_error_text(&error.to_string()),
        recovery_hint: None,
        safe_context: BTreeMap::new(),
        source_chain,
    }
}

fn runtime_db_failure_context(error: &AnyhowError) -> BTreeMap<String, String> {
    let mut context = BTreeMap::new();
    if let Some(failure) = holon_storage::persistence::persistence_failure(error) {
        let certainty = match failure.certainty() {
            PersistenceCertainty::DefinitelyNotCommitted => "definitely_not_committed",
            PersistenceCertainty::Indeterminate => "indeterminate",
        };
        context.insert("phase".into(), failure.phase().as_str().into());
        context.insert("certainty".into(), certainty.into());
        context.insert("persistence_certainty".into(), certainty.into());
        context.insert(
            "attempt".into(),
            if holon_storage::persistence::is_original_input_recovery_failure(error) {
                "recovery"
            } else {
                "original"
            }
            .into(),
        );
        if let Some(operation) = failure.operation() {
            context.insert("operation".into(), operation.into());
        }
        if let Some(table) = failure.table() {
            context.insert("table".into(), table.into());
        }
    } else if error.chain().any(|source| {
        source
            .downcast_ref::<rusqlite::Error>()
            .is_some_and(crate::runtime_db::connection::is_sqlite_locked)
    }) && holon_storage::persistence::retryable_db_error(error).is_none()
    {
        context.insert("missing_evidence".into(), "no_transaction_marker".into());
    }
    if holon_storage::persistence::is_original_input_recovery_failure(error) {
        context
            .entry("attempt".into())
            .or_insert_with(|| "recovery".into());
    }
    if let Some(code) = crate::runtime_db::persistence::sqlite_extended_code(error) {
        context.insert("sqlite_code".into(), (code & 0xff).to_string());
        context.insert("sqlite_extended_code".into(), code.to_string());
    }
    context
}

pub fn collect_runtime_error_source_chain(error: &AnyhowError) -> Vec<String> {
    let mut seen = BTreeSet::new();
    error
        .chain()
        .filter_map(|source| {
            if let Some(tool_error) = source.downcast_ref::<ToolError>() {
                return Some(tool_error.message.clone());
            }
            if source.downcast_ref::<ProviderTransportError>().is_some() {
                return None;
            }
            if let Some(runtime_error) = source.downcast_ref::<RuntimeError>() {
                return Some(runtime_error.descriptor.operator_message.clone());
            }
            Some(source.to_string())
        })
        .map(|message| sanitize_runtime_error_text(&message))
        .filter(|message| !message.is_empty())
        .filter(|message| seen.insert(message.clone()))
        .take(SOURCE_CHAIN_MAX_ENTRIES)
        .collect()
}

fn descriptor_from_tool_error(
    tool_error: &ToolError,
    source_chain: Vec<String>,
) -> RuntimeErrorDescriptor {
    let mut safe_context = BTreeMap::new();
    if let Some(details) = tool_error
        .details
        .as_ref()
        .and_then(serde_json::Value::as_object)
    {
        for (key, value) in details {
            if is_safe_context_key(key) {
                if let Some(value) = value.as_str() {
                    safe_context.insert(key.clone(), sanitize_runtime_error_text(value));
                } else if value.is_number() || value.is_boolean() {
                    safe_context.insert(key.clone(), value.to_string());
                }
            }
        }
    }
    RuntimeErrorDescriptor {
        domain: tool_error.domain.unwrap_or(RuntimeErrorDomain::Tool),
        code: tool_error.kind.clone(),
        retryable: tool_error.retryable,
        operator_message: sanitize_runtime_error_text(&tool_error.message),
        recovery_hint: tool_error
            .recovery_hint
            .as_deref()
            .map(sanitize_runtime_error_text),
        safe_context,
        source_chain,
    }
}

fn merge_source_chains(primary: Vec<String>, secondary: Vec<String>) -> Vec<String> {
    let mut seen = BTreeSet::new();
    primary
        .into_iter()
        .chain(secondary)
        .map(|message| sanitize_runtime_error_text(&message))
        .filter(|message| !message.is_empty())
        .filter(|message| seen.insert(message.clone()))
        .take(SOURCE_CHAIN_MAX_ENTRIES)
        .collect()
}

fn provider_operator_message(
    kind: &str,
    code: Option<&str>,
    diagnostics: Option<&crate::provider::ProviderTransportDiagnostics>,
    context: &BTreeMap<String, String>,
) -> String {
    if let Some(diagnostics) =
        diagnostics.filter(|diagnostics| diagnostics.stage == "oauth_refresh")
    {
        let provider = context
            .get("model_ref")
            .or_else(|| context.get("provider"))
            .map(String::as_str)
            .unwrap_or("unknown");
        let reason = diagnostics
            .source_chain
            .first()
            .map(|message| sanitize_runtime_error_text(message))
            .unwrap_or_else(|| "OAuth refresh failed (refresh_failed)".into());
        return format!("provider request failed for {provider}: {kind}: {reason}");
    }
    let mut message = format!("provider request failed: {kind}");
    let Some(code) = code.filter(|code| *code != kind) else {
        return message;
    };
    message.push_str(&format!(" ({code}"));
    if let Some(summary) = provider_operator_detail_summary(context) {
        message.push_str(": ");
        message.push_str(&summary);
    }
    if let Some(hint) = provider_code_hint(code) {
        message.push_str("; ");
        message.push_str(hint);
    }
    message.push(')');
    message
}

/// Numeric evidence rendered in the operator message, in a stable order.
/// Only these keys are surfaced; the bounded list keeps the summary short and
/// prevents unrelated provider detail from reaching operator-facing text.
const PROVIDER_OPERATOR_DETAIL_KEYS: &[&str] = &[
    "image_count",
    "max_images",
    "decoded_bytes",
    "max_decoded_bytes",
    "max_paths",
];

fn provider_operator_detail_summary(context: &BTreeMap<String, String>) -> Option<String> {
    let pairs: Vec<String> = PROVIDER_OPERATOR_DETAIL_KEYS
        .iter()
        .filter_map(|key| context.get(*key).map(|value| format!("{key}={value}")))
        .collect();
    (!pairs.is_empty()).then(|| pairs.join(", "))
}

fn provider_code_hint(code: &str) -> Option<&'static str> {
    match code {
        "image_budget_exceeded" | "image_scan_budget_exceeded" => {
            Some("reduce or split current image attachments")
        }
        _ => None,
    }
}

fn provider_recovery_hint(
    kind: &str,
    diagnostics: Option<&crate::provider::ProviderTransportDiagnostics>,
) -> Option<String> {
    match kind {
        "auth_error" => Some("check provider authentication and credentials; sign in again if OAuth credentials were rejected".into()),
        "rate_limited" => Some("retry after the provider rate limit resets".into()),
        "timeout" | "server_error" => Some("retry the provider request".into()),
        "connection" if diagnostics.is_some_and(|d| d.stage == "oauth_refresh") => Some(
            "the provider network or OAuth discovery endpoint is temporarily unavailable; retry the request later"
                .into(),
        ),
        "connection" => Some("retry the provider request".into()),
        _ => None,
    }
}

fn insert_optional_context(context: &mut BTreeMap<String, String>, key: &str, value: Option<&str>) {
    if let Some(value) = value.filter(|value| !value.trim().is_empty()) {
        context.insert(key.into(), sanitize_runtime_error_text(value));
    }
}

fn is_safe_context_key(key: &str) -> bool {
    matches!(
        key,
        "agent_id"
            | "field"
            | "task_id"
            | "timer_id"
            | "work_item_id"
            | "message_id"
            | "turn_id"
            | "run_id"
            | "tool_execution_id"
            | "provider"
            | "model_ref"
            | "stage"
            | "status"
            | "cause_code"
            | "record_type"
            | "record_id"
            | "repair_admitted"
            | "existing_status"
            | "incoming_status"
            | "expected_revision"
            | "actual_revision"
            | "operation"
            | "predicate"
            | "recovery_disposition"
            | "activation_id"
            | "predecessor_activation_id"
            | "source_turn_id"
            | "batch_activation_id"
            | "io_kind"
            | "os_error"
            | "quota"
            | "limit"
            | "observed"
            | "image_count"
            | "max_images"
            | "decoded_bytes"
            | "max_decoded_bytes"
            | "max_paths"
            | "count_complete"
            | "round"
            | "managed_tool_calls"
            | "next_retry_at"
            | "commit_state"
            | "prior_commit_state"
            | "failed_domains"
            | "identity_incarnation"
            | "delivery_id"
            | "recoverable"
    )
}

/// Wait-owner uniqueness violations (migration 44 partial unique indexes) are
/// transient convergence races, not permanent state damage: the next wait
/// registration cancels the stale unresolved row. Classify them as retryable so
/// the host rebuilds the runtime loop instead of leaving the agent stopped.
/// Match only the two migration 44 owner-index messages: the migration 43
/// trigger-message index shares the `agent_id` prefix, but a duplicate trigger
/// is not repaired by owner convergence, so it must stay non-retryable.
fn is_wait_owner_uniqueness_message(message: &str) -> bool {
    matches!(
        message,
        "UNIQUE constraint failed: wait_conditions.agent_id"
            | "UNIQUE constraint failed: wait_conditions.agent_id, wait_conditions.work_item_id"
    )
}

fn is_wait_owner_uniqueness_violation(source: &(dyn std::error::Error + 'static)) -> bool {
    if let Some(db_error) = source.downcast_ref::<rusqlite::Error>() {
        return matches!(
            db_error,
            rusqlite::Error::SqliteFailure(inner, Some(message))
                if inner.code == rusqlite::ErrorCode::ConstraintViolation
                    && is_wait_owner_uniqueness_message(message)
        );
    }
    is_wait_owner_uniqueness_message(&source.to_string())
}

#[cfg(holon_lib_test_shard = "d")]
#[cfg(test)]
mod tests {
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

        let wrapped_indeterminate =
            AnyhowError::new(TaskTransitionRetryExhausted::new(indeterminate));
        let descriptor = describe_runtime_error(&wrapped_indeterminate);
        assert!(!descriptor.retryable);
    }
}
