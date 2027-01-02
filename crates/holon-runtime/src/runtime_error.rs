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

/// Whether the public non-force deletion fence/job itself was durably accepted,
/// tracked independently of the failing storage or post-commit step's own
/// [`PersistenceCertainty`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeletionAcceptanceCertainty {
    NotAccepted,
    Accepted,
    Unknown,
}

impl DeletionAcceptanceCertainty {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NotAccepted => "not_accepted",
            Self::Accepted => "accepted",
            Self::Unknown => "unknown",
        }
    }
}

/// Sanitized, bounded attribution marker attached to public non-force deletion
/// request errors so `describe_runtime_error` can project request/stage/SQLite
/// diagnostics into `safe_context` without altering taxonomy precedence or
/// leaking raw error chains, SQL, paths, or payloads.
#[derive(Debug, Clone)]
pub struct PublicAgentDeletionDiagnosticContext {
    pub agent_id: String,
    pub identity_incarnation: Option<u64>,
    pub deletion_stage: &'static str,
    pub operation: &'static str,
    pub default_phase: &'static str,
    pub deletion_accepted: DeletionAcceptanceCertainty,
    pub deletion_id: Option<String>,
    pub deletion_job_created: Option<bool>,
}

impl std::fmt::Display for PublicAgentDeletionDiagnosticContext {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("public agent deletion failed")
    }
}

impl std::error::Error for PublicAgentDeletionDiagnosticContext {}

#[derive(Debug, Clone)]
struct AttachedPublicDeletionDiagnostic {
    safe_summary: &'static str,
    context: PublicAgentDeletionDiagnosticContext,
}

impl std::fmt::Display for AttachedPublicDeletionDiagnostic {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.safe_summary)
    }
}

impl std::error::Error for AttachedPublicDeletionDiagnostic {}

pub fn has_public_deletion_diagnostic(error: &AnyhowError) -> bool {
    find_public_deletion_diagnostic(error).is_some()
}

pub fn attach_public_deletion_diagnostic(
    error: AnyhowError,
    context: PublicAgentDeletionDiagnosticContext,
) -> AnyhowError {
    if has_public_deletion_diagnostic(&error) {
        error
    } else {
        let classified = describe_runtime_error_classified(&error);
        let safe_summary = static_public_deletion_operator_message(&classified);
        error.context(AttachedPublicDeletionDiagnostic {
            safe_summary,
            context,
        })
    }
}

fn find_public_deletion_diagnostic(
    error: &AnyhowError,
) -> Option<&PublicAgentDeletionDiagnosticContext> {
    error
        .downcast_ref::<AttachedPublicDeletionDiagnostic>()
        .map(|attached| &attached.context)
        .or_else(|| error.downcast_ref::<PublicAgentDeletionDiagnosticContext>())
        .or_else(|| {
            error.chain().find_map(|source| {
                source
                    .downcast_ref::<AttachedPublicDeletionDiagnostic>()
                    .map(|attached| &attached.context)
                    .or_else(|| source.downcast_ref::<PublicAgentDeletionDiagnosticContext>())
            })
        })
}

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
            "runtime_db_busy"
                | "runtime_db_locked"
                | "runtime_db_full"
                | "runtime_db_outcome_unknown"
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
    let mut descriptor = describe_runtime_error_classified(error);
    apply_public_deletion_diagnostic_context(error, &mut descriptor);
    descriptor
}

fn describe_runtime_error_classified(error: &AnyhowError) -> RuntimeErrorDescriptor {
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
    if let Some(post_commit) = error
        .chain()
        .find_map(|source| source.downcast_ref::<crate::runtime::TimerCreationPostCommitError>())
    {
        // The timer row is committed; a resent create request would add a
        // second timer, so the failure is reported as non-retryable.
        let report = RuntimeError::new(
            RuntimeErrorDomain::Runtime,
            "timer_create_post_commit_failed",
            "timer was created but a post-commit step failed",
        )
        .with_retryable(false)
        .with_recovery_hint(
            "Do not resend the create request; look up the timer by timer_id before any retry",
        )
        .with_safe_context("commit_state", "committed")
        .with_safe_context("stage", post_commit.stage.as_str())
        .with_safe_context("timer_id", post_commit.timer_id.clone());
        let mut descriptor = report.descriptor().clone();
        descriptor.source_chain = collect_runtime_error_source_chain(error);
        return descriptor;
    }
    if let Some(calendar) = error
        .chain()
        .find_map(|source| source.downcast_ref::<holon_domain::calendar::CalendarInputError>())
    {
        let (code, message) = match calendar.kind() {
            holon_domain::calendar::CalendarInputErrorKind::EmptyExpression => (
                "timer_calendar_expression_empty",
                "calendar_expression must not be empty",
            ),
            holon_domain::calendar::CalendarInputErrorKind::ExpressionTooLong => (
                "timer_calendar_expression_too_long",
                "calendar_expression exceeds the supported length",
            ),
            holon_domain::calendar::CalendarInputErrorKind::InvalidExpression => (
                "timer_calendar_expression_invalid",
                "calendar_expression must be a valid five-field expression",
            ),
            holon_domain::calendar::CalendarInputErrorKind::InvalidTimezone => (
                "timer_timezone_invalid",
                "timezone must be a valid IANA timezone",
            ),
            holon_domain::calendar::CalendarInputErrorKind::NoFutureOccurrence => (
                "timer_calendar_no_future_occurrence",
                "calendar_expression has no future occurrence",
            ),
        };
        return RuntimeError::validation(code, message).descriptor().clone();
    }
    if error
        .chain()
        .any(|source| source.is::<holon_domain::TimerRangeError>())
    {
        if error.chain().any(|source| {
            source.downcast_ref::<holon_domain::TimerRangeError>()
                == Some(&crate::runtime::TIMER_RANGE_INTERVAL)
        }) {
            return RuntimeError::validation(
                "timer_interval_out_of_range",
                "interval_ms leaves the supported timer range",
            )
            .descriptor()
            .clone();
        }
        return RuntimeError::validation(
            "timer_duration_out_of_range",
            "duration_ms leaves the supported timer range",
        )
        .descriptor()
        .clone();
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

    if holon_storage::persistence::persistence_certainty(error)
        == Some(PersistenceCertainty::DefinitelyNotCommitted)
        && error.chain().any(|source| {
            source
                .downcast_ref::<rusqlite::Error>()
                .is_some_and(crate::runtime_db::connection::is_sqlite_full)
        })
    {
        return RuntimeErrorDescriptor {
            domain: RuntimeErrorDomain::Storage,
            code: "runtime_db_full".into(),
            retryable: true,
            operator_message: "runtime database is full".into(),
            recovery_hint: Some("retry the operation after storage space is available".into()),
            safe_context: runtime_db_failure_context(error),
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
            crate::runtime_db::task_snapshot::TaskSnapshotError::RetiredScope => {
                return RuntimeErrorDescriptor {
                    domain: RuntimeErrorDomain::Conflict,
                    code: "task_scope_retired".into(),
                    retryable: false,
                    operator_message: "task scope retired or has no state".into(),
                    recovery_hint: None,
                    safe_context: runtime_db_failure_context(error),
                    source_chain: Vec::new(),
                };
            }
            crate::runtime_db::task_snapshot::TaskSnapshotError::ForeignRecord(key) => {
                let mut safe_context = runtime_db_failure_context(error);
                safe_context.insert("task_family".into(), format!("{:?}", key.family));
                safe_context.insert("record_id".into(), key.id.clone());
                return RuntimeErrorDescriptor {
                    domain: RuntimeErrorDomain::Task,
                    code: "task_foreign_record".into(),
                    retryable: false,
                    operator_message: "task belongs to another agent".into(),
                    recovery_hint: None,
                    safe_context,
                    source_chain: Vec::new(),
                };
            }
            crate::runtime_db::task_snapshot::TaskSnapshotError::NeedsPreparation(key) => {
                let mut safe_context = runtime_db_failure_context(error);
                safe_context.insert("task_family".into(), format!("{:?}", key.family));
                safe_context.insert("record_id".into(), key.id.clone());
                return RuntimeErrorDescriptor {
                    domain: RuntimeErrorDomain::Storage,
                    code: "task_needs_preparation".into(),
                    retryable: false,
                    operator_message: "task domain requires preparation".into(),
                    recovery_hint: None,
                    safe_context,
                    source_chain: Vec::new(),
                };
            }
            crate::runtime_db::task_snapshot::TaskSnapshotError::CoverageNeedsPreparation => {
                return RuntimeErrorDescriptor {
                    domain: RuntimeErrorDomain::Storage,
                    code: "task_coverage_needs_preparation".into(),
                    retryable: false,
                    operator_message: "task coverage requires preparation".into(),
                    recovery_hint: None,
                    safe_context: runtime_db_failure_context(error),
                    source_chain: Vec::new(),
                };
            }
            crate::runtime_db::task_snapshot::TaskSnapshotError::LegacyImportPending => {
                return RuntimeErrorDescriptor {
                    domain: RuntimeErrorDomain::Storage,
                    code: "task_legacy_import_pending".into(),
                    retryable: false,
                    operator_message: "task legacy import is not sealed".into(),
                    recovery_hint: None,
                    safe_context: runtime_db_failure_context(error),
                    source_chain: Vec::new(),
                };
            }
            crate::runtime_db::task_snapshot::TaskSnapshotError::ResourceExhausted(detail) => {
                let mut safe_context = runtime_db_failure_context(error);
                safe_context.insert("detail".into(), (*detail).to_string());
                return RuntimeErrorDescriptor {
                    domain: RuntimeErrorDomain::Storage,
                    code: "task_resource_exhausted".into(),
                    retryable: false,
                    operator_message: "task domain resource budget exceeded".into(),
                    recovery_hint: None,
                    safe_context,
                    source_chain: Vec::new(),
                };
            }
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

    if let Some(input_error) = error.chain().find_map(|source| {
        source
            .downcast_ref::<crate::runtime_db::input_evidence_snapshot::InputEvidenceSnapshotError>(
            )
    }) {
        use crate::runtime_db::input_evidence_snapshot::{
            InputEvidenceSnapshotError, InputPreparationFailureKind,
        };
        match input_error {
            InputEvidenceSnapshotError::PreparationFailed {
                scope,
                detail,
                failure,
            } => {
                let domain = match failure.kind {
                    InputPreparationFailureKind::Io => RuntimeErrorDomain::Io,
                    InputPreparationFailureKind::StorageWrite
                    | InputPreparationFailureKind::StorageRead => RuntimeErrorDomain::Storage,
                    InputPreparationFailureKind::Other => RuntimeErrorDomain::Runtime,
                };
                let mut safe_context = BTreeMap::from([
                    ("agent_id".into(), scope.agent_id.clone()),
                    (
                        "identity_incarnation".into(),
                        scope.identity_incarnation.to_string(),
                    ),
                    ("preparation_state".into(), "failed".into()),
                    ("failure_kind".into(), failure.kind.code_slug().into()),
                    ("attempts".into(), failure.attempts.to_string()),
                    (
                        "last_failed_at".into(),
                        failure
                            .last_failed_at
                            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
                    ),
                    ("detail".into(), (*detail).to_string()),
                ]);
                if let Some(operation) = failure.operation.as_ref() {
                    safe_context.insert("operation".into(), operation.clone());
                }
                if let Some(code) = failure.sqlite_code {
                    safe_context.insert("sqlite_code".into(), code.to_string());
                }
                if let Some(ext) = failure.sqlite_extended_code {
                    safe_context.insert("sqlite_extended_code".into(), ext.to_string());
                }
                if let Some(io_kind) = failure.io_kind.as_ref() {
                    safe_context.insert("io_kind".into(), io_kind.clone());
                }
                if let Some(os_error) = failure.os_error {
                    safe_context.insert("os_error".into(), os_error.to_string());
                }
                let recovery_hint = if failure.sqlite_code == Some(rusqlite::ffi::SQLITE_FULL) {
                    "free disk space and retry input-evidence preparation"
                } else if failure.retryable {
                    "resolve the underlying storage or environment fault and retry"
                } else {
                    "inspect the recorded input-evidence preparation failure and agent diagnostics before retrying"
                };
                return RuntimeErrorDescriptor {
                    domain,
                    code: "input_evidence_preparation_failed".into(),
                    retryable: failure.retryable,
                    operator_message: sanitize_runtime_error_text(&input_error.to_string()),
                    recovery_hint: Some(recovery_hint.into()),
                    safe_context,
                    source_chain,
                };
            }
            InputEvidenceSnapshotError::NeedsPreparation { scope, .. } => {
                let mut safe_context =
                    BTreeMap::from([("preparation_state".into(), "record_unqualified".into())]);
                if let Some(scope) = scope {
                    safe_context.insert("agent_id".into(), scope.agent_id.clone());
                    safe_context.insert(
                        "identity_incarnation".into(),
                        scope.identity_incarnation.to_string(),
                    );
                }
                return RuntimeErrorDescriptor {
                    domain: RuntimeErrorDomain::Storage,
                    code: "input_evidence_needs_preparation".into(),
                    retryable: false,
                    operator_message: sanitize_runtime_error_text(&input_error.to_string()),
                    recovery_hint: Some(
                        "prepare or repair the unqualified input-evidence record before retrying"
                            .into(),
                    ),
                    safe_context,
                    source_chain,
                };
            }
            InputEvidenceSnapshotError::UnprovableAttemptTurn(unprovable) => {
                let mut safe_context = BTreeMap::from([
                    ("agent_id".into(), unprovable.agent_id.clone()),
                    ("attempt_id".into(), unprovable.attempt_id.clone()),
                    ("preparation_state".into(), "unprovable_attempt_turn".into()),
                ]);
                if let Some(turn_id) = unprovable.turn_id.as_ref() {
                    safe_context.insert("turn_id".into(), turn_id.clone());
                }
                if let Some(source_message_id) = unprovable.source_message_id.as_ref() {
                    safe_context.insert("message_id".into(), source_message_id.clone());
                }
                return RuntimeErrorDescriptor {
                    domain: RuntimeErrorDomain::Storage,
                    code: "input_evidence_unprovable_attempt_turn".into(),
                    retryable: false,
                    operator_message: sanitize_runtime_error_text(&input_error.to_string()),
                    recovery_hint: Some(
                        "recover the historical attempt/turn lineage through explicit preparation before retrying"
                            .into(),
                    ),
                    safe_context,
                    source_chain,
                };
            }
            _ => {}
        }
    }

    if error.chain().any(|source| {
        source
            .downcast_ref::<crate::host::RuntimeHostUnavailable>()
            .is_some()
    }) {
        return RuntimeErrorDescriptor {
            domain: RuntimeErrorDomain::Runtime,
            code: "runtime_host_unavailable".into(),
            retryable: false,
            operator_message: "runtime host is no longer available".into(),
            recovery_hint: None,
            safe_context: BTreeMap::new(),
            source_chain: Vec::new(),
        };
    }

    if let Some(join_error) = error
        .chain()
        .find_map(|source| source.downcast_ref::<tokio::task::JoinError>())
    {
        let code = if join_error.is_cancelled() {
            "runtime_task_cancelled"
        } else {
            "runtime_task_panicked"
        };
        return RuntimeErrorDescriptor {
            domain: RuntimeErrorDomain::Runtime,
            code: code.into(),
            retryable: false,
            operator_message: "runtime background task did not complete".into(),
            recovery_hint: None,
            safe_context: BTreeMap::new(),
            source_chain: Vec::new(),
        };
    }

    if error
        .chain()
        .any(|source| source.downcast_ref::<rusqlite::Error>().is_some())
        || nested_persistence_failure.is_some()
    {
        let sqlite_code =
            crate::runtime_db::persistence::sqlite_extended_code(error).map(|code| code & 0xff);
        let (code, operator_message) = match sqlite_code {
            Some(rusqlite::ffi::SQLITE_FULL) => ("runtime_db_full", "runtime database is full"),
            Some(rusqlite::ffi::SQLITE_CONSTRAINT) => (
                "runtime_db_constraint",
                "runtime database constraint failed",
            ),
            Some(rusqlite::ffi::SQLITE_READONLY) => {
                ("runtime_db_readonly", "runtime database is read-only")
            }
            Some(rusqlite::ffi::SQLITE_CORRUPT | rusqlite::ffi::SQLITE_NOTADB) => {
                ("runtime_db_corrupt", "runtime database integrity error")
            }
            Some(rusqlite::ffi::SQLITE_IOERR | rusqlite::ffi::SQLITE_CANTOPEN) => {
                ("runtime_db_io_error", "runtime database I/O error")
            }
            Some(rusqlite::ffi::SQLITE_ABORT) => {
                ("runtime_db_aborted", "runtime database operation aborted")
            }
            _ => ("runtime_db_error", "runtime database operation failed"),
        };
        // Keep static operator_message and sanitized source_chain (matching
        // runtime_db_locked/runtime_db_full); task diagnostic logging never
        // emits source_chain, while callers such as authentication lookup
        // retain sanitized SQLite source context.
        return RuntimeErrorDescriptor {
            domain: RuntimeErrorDomain::Storage,
            code: code.into(),
            retryable: false,
            operator_message: operator_message.into(),
            recovery_hint: None,
            safe_context: runtime_db_failure_context(error),
            source_chain,
        };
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
    if let Some(read_context) = error.downcast_ref::<holon_storage::RuntimeDbReadContext>() {
        context.insert("operation".into(), read_context.operation().into());
        context.insert("phase".into(), read_context.phase().into());
    }
    if let Some(retryable) = error
        .chain()
        .find_map(|source| source.downcast_ref::<holon_storage::RuntimeDbRetryableError>())
    {
        if let Some(code) = retryable.sqlite_code() {
            context.insert("sqlite_code".into(), code.to_string());
        }
        if let Some(code) = retryable.sqlite_extended_code() {
            context.insert("sqlite_extended_code".into(), code.to_string());
        }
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
            if source.downcast_ref::<ProviderTransportError>().is_some()
                || source
                    .downcast_ref::<PublicAgentDeletionDiagnosticContext>()
                    .is_some()
            {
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
            | "preparation_state"
            | "failure_kind"
            | "attempts"
            | "last_failed_at"
            | "sqlite_code"
            | "sqlite_extended_code"
            | "sqlite_code_status"
            | "attempt_id"
            | "detail"
            | "actor"
            | "phase"
            | "certainty"
            | "persistence_certainty"
            | "deletion_stage"
            | "deletion_accepted"
            | "deletion_id"
            | "deletion_job_created"
            | "error_category"
            | "missing_evidence"
            | "table"
            | "attempt"
    )
}

fn sanitize_deletion_diagnostic_token(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 96 {
        return None;
    }
    if trimmed
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.' | ':'))
    {
        Some(trimmed.to_owned())
    } else {
        None
    }
}

fn error_has_execution_unsettled_marker(error: &AnyhowError) -> Option<&'static str> {
    use crate::runtime_db::deletion_admission::DeletionAdmissionExecutionUnsettled;
    error
        .downcast_ref::<DeletionAdmissionExecutionUnsettled>()
        .map(DeletionAdmissionExecutionUnsettled::reason)
        .or_else(|| {
            error.chain().find_map(|source| {
                source
                    .downcast_ref::<DeletionAdmissionExecutionUnsettled>()
                    .map(DeletionAdmissionExecutionUnsettled::reason)
            })
        })
}

fn resolve_deletion_sqlite_codes(error: &AnyhowError) -> Option<(i32, i32)> {
    if let Some(extended) = crate::runtime_db::persistence::sqlite_extended_code(error) {
        return Some((extended & 0xff, extended));
    }
    if let Some(extended) = holon_storage::persistence::persistence_failure(error)
        .and_then(|failure| failure.sqlite_extended_code())
    {
        return Some((extended & 0xff, extended));
    }
    if let Some(retryable) = holon_storage::persistence::retryable_db_error(error) {
        return match (retryable.sqlite_code(), retryable.sqlite_extended_code()) {
            (Some(code), Some(extended)) => Some((code, extended)),
            (None, Some(extended)) => Some((extended & 0xff, extended)),
            (Some(code), None) => Some((code, code)),
            (None, None) => None,
        };
    }
    None
}

fn classify_public_deletion_error_category(
    error: &AnyhowError,
    sqlite_codes: Option<(i32, i32)>,
) -> &'static str {
    if error_has_execution_unsettled_marker(error).is_some() {
        return "deletion_execution_unsettled";
    }
    let has_locked_sqlite = error.chain().any(|source| {
        source
            .downcast_ref::<rusqlite::Error>()
            .is_some_and(crate::runtime_db::connection::is_sqlite_locked)
    }) || sqlite_codes.is_some_and(|(primary, _)| {
        matches!(
            primary,
            rusqlite::ffi::SQLITE_BUSY | rusqlite::ffi::SQLITE_LOCKED
        )
    });
    if has_locked_sqlite {
        return "sqlite_lock";
    }
    if sqlite_codes.is_some() {
        return "sqlite_failure";
    }
    if error
        .chain()
        .any(|source| source.downcast_ref::<rusqlite::Error>().is_some())
    {
        return "sqlite_driver_no_code";
    }
    if holon_storage::persistence::retryable_db_error(error).is_some() {
        return "reader_pool_timeout";
    }
    if error
        .chain()
        .any(|source| source.downcast_ref::<RuntimeDbProtectionError>().is_some())
    {
        return "storage_quarantined";
    }
    if error.chain().any(|source| {
        source
            .downcast_ref::<crate::runtime::mutation_owner::MutationOwnerError>()
            .is_some()
    }) {
        return "mutation_owner";
    }
    if error.chain().any(|source| {
        source
            .downcast_ref::<RuntimeStateTransitionConflict>()
            .is_some()
    }) {
        return "state_transition_conflict";
    }
    if error.chain().any(|source| {
        source
            .downcast_ref::<crate::host::ExternalMutationWorkerStopped>()
            .is_some()
    }) {
        return "mutation_worker_stopped";
    }
    if error
        .chain()
        .any(|source| source.downcast_ref::<std::io::Error>().is_some())
    {
        return "io_error";
    }
    if holon_storage::persistence::persistence_failure(error).is_some_and(|failure| {
        failure.phase() == crate::runtime_db::persistence::PersistenceFailurePhase::Callback
    }) {
        return "transaction_callback_non_sqlite";
    }
    "runtime_internal"
}

fn static_public_deletion_operator_message(descriptor: &RuntimeErrorDescriptor) -> &'static str {
    match descriptor.code.as_str() {
        "runtime_db_outcome_unknown" => "runtime database operation outcome is unknown",
        "runtime_db_busy" => "runtime database is temporarily busy",
        "runtime_db_locked" => "runtime database is locked",
        "runtime_db_full" => "runtime database is full",
        "runtime_db_constraint" => "runtime database constraint failed",
        "runtime_db_readonly" => "runtime database is read-only",
        "runtime_db_corrupt" => "runtime database integrity error",
        "runtime_db_io_error" => "runtime database I/O error",
        "runtime_db_aborted" => "runtime database operation aborted",
        "runtime_db_quarantined" => "runtime database is quarantined",
        "runtime_db_error" => "runtime database operation failed",
        "agent_mutation_busy" => "target agent mutation owner is temporarily busy",
        "agent_mutation_owner_replaced" => "target agent mutation owner was replaced",
        "agent_reconciliation_pending" => {
            "target agent is awaiting reconciliation of a prior mutation"
        }
        "runtime_commit_outcome_unknown" => "prior runtime mutation commit outcome is unknown",
        "runtime_post_commit_publication_failed" => {
            "runtime mutation committed but derived publication failed"
        }
        "runtime_invariant_violation" => "runtime invariant check failed",
        "runtime_host_unavailable" => "runtime host is no longer available",
        "runtime_task_cancelled" | "runtime_task_panicked" => {
            "runtime background task did not complete"
        }
        "io_error" => "I/O operation failed",
        _ => "public agent deletion failed",
    }
}

fn apply_public_deletion_diagnostic_context(
    error: &AnyhowError,
    descriptor: &mut RuntimeErrorDescriptor,
) {
    let Some(diag) = find_public_deletion_diagnostic(error) else {
        return;
    };

    // Never expose raw error chains or dynamic message/hint text on public
    // deletion diagnostics; keep exact taxonomy domain, code, and retryable.
    descriptor.source_chain.clear();
    descriptor.operator_message = static_public_deletion_operator_message(descriptor).into();
    if descriptor.domain == RuntimeErrorDomain::Unknown
        || descriptor.code == "runtime_db_quarantined"
        || error
            .chain()
            .any(|source| source.is::<RuntimeStateTransitionConflict>())
    {
        descriptor.recovery_hint = None;
    }

    let unmarked_reader_timeout = holon_storage::persistence::persistence_certainty(error)
        .is_none()
        && holon_storage::persistence::retryable_db_error(error).is_some();
    let op_persistence_certainty = match holon_storage::persistence::persistence_certainty(error) {
        Some(PersistenceCertainty::DefinitelyNotCommitted) => "definitely_not_committed",
        Some(PersistenceCertainty::Indeterminate) => "indeterminate",
        None if unmarked_reader_timeout => "unknown",
        None => match descriptor
            .safe_context
            .get("persistence_certainty")
            .map(String::as_str)
        {
            Some("definitely_not_committed") => "definitely_not_committed",
            Some("indeterminate") => "indeterminate",
            _ => match descriptor
                .safe_context
                .get("commit_state")
                .map(String::as_str)
            {
                Some("definitely_not_committed") => "definitely_not_committed",
                _ => "unknown",
            },
        },
    };

    let request_commit_state = match diag.deletion_accepted {
        DeletionAcceptanceCertainty::Accepted => "committed",
        DeletionAcceptanceCertainty::NotAccepted
            if op_persistence_certainty == "definitely_not_committed" =>
        {
            "definitely_not_committed"
        }
        DeletionAcceptanceCertainty::NotAccepted | DeletionAcceptanceCertainty::Unknown => {
            "unknown"
        }
    };

    if diag.deletion_accepted == DeletionAcceptanceCertainty::Accepted {
        if matches!(
            descriptor.code.as_str(),
            "runtime_db_busy"
                | "runtime_db_locked"
                | "runtime_db_outcome_unknown"
                | "agent_mutation_busy"
                | "agent_mutation_owner_replaced"
                | "agent_reconciliation_pending"
        ) {
            descriptor.recovery_hint =
                Some("inspect current deletion status; deletion was already accepted".into());
        }
    } else if descriptor.code == "runtime_db_busy"
        && (diag.deletion_accepted != DeletionAcceptanceCertainty::NotAccepted
            || op_persistence_certainty != "definitely_not_committed")
    {
        descriptor.recovery_hint = Some("inspect current deletion status before retrying".into());
    }

    let sqlite_codes = resolve_deletion_sqlite_codes(error);
    let error_category = classify_public_deletion_error_category(error, sqlite_codes);

    let replace_generic_operation =
        match descriptor.safe_context.get("operation").map(String::as_str) {
            None => true,
            Some(
                "unknown"
                | "runtime_db.transaction"
                | "reader pool checkout"
                | "reader pool admission"
                | "reader pool blocking admission"
                | "reading runtime db",
            ) => true,
            Some(_) => false,
        };
    if replace_generic_operation {
        descriptor
            .safe_context
            .insert("operation".into(), diag.operation.into());
    }

    let replace_generic_phase = match descriptor.safe_context.get("phase").map(String::as_str) {
        None | Some("unknown") => true,
        Some(_) => false,
    };
    if replace_generic_phase {
        descriptor
            .safe_context
            .insert("phase".into(), diag.default_phase.into());
    }

    descriptor
        .safe_context
        .insert("actor".into(), "control_request".into());
    if let Some(agent_id) = sanitize_deletion_diagnostic_token(&diag.agent_id) {
        descriptor.safe_context.insert("agent_id".into(), agent_id);
    }
    if let Some(incarnation) = diag.identity_incarnation {
        descriptor
            .safe_context
            .entry("identity_incarnation".into())
            .or_insert_with(|| incarnation.to_string());
    }
    descriptor
        .safe_context
        .insert("deletion_stage".into(), diag.deletion_stage.into());
    descriptor
        .safe_context
        .entry("stage".into())
        .or_insert_with(|| diag.deletion_stage.into());
    descriptor.safe_context.insert(
        "deletion_accepted".into(),
        diag.deletion_accepted.as_str().into(),
    );
    if let Some(deletion_id) = diag
        .deletion_id
        .as_deref()
        .and_then(sanitize_deletion_diagnostic_token)
    {
        descriptor
            .safe_context
            .insert("deletion_id".into(), deletion_id);
    }
    if let Some(created) = diag.deletion_job_created {
        descriptor
            .safe_context
            .insert("deletion_job_created".into(), created.to_string());
    }
    descriptor.safe_context.insert(
        "persistence_certainty".into(),
        op_persistence_certainty.into(),
    );
    descriptor
        .safe_context
        .insert("commit_state".into(), request_commit_state.into());

    match sqlite_codes {
        Some((primary, extended)) => {
            descriptor
                .safe_context
                .insert("sqlite_code".into(), primary.to_string());
            descriptor
                .safe_context
                .insert("sqlite_extended_code".into(), extended.to_string());
            descriptor
                .safe_context
                .insert("sqlite_code_status".into(), "present".into());
        }
        None => {
            descriptor.safe_context.remove("sqlite_code");
            descriptor.safe_context.remove("sqlite_extended_code");
            descriptor
                .safe_context
                .insert("sqlite_code_status".into(), "missing".into());
        }
    }
    descriptor
        .safe_context
        .insert("error_category".into(), error_category.into());
    if let Some(unsettled_reason) = error_has_execution_unsettled_marker(error) {
        descriptor
            .safe_context
            .entry("missing_evidence".into())
            .or_insert_with(|| unsettled_reason.into());
    }

    // Strict allowlist & token-bound check on every outgoing context pair.
    descriptor.safe_context.retain(|key, value| {
        if !is_safe_context_key(key) {
            return false;
        }
        match sanitize_deletion_diagnostic_token(value) {
            Some(clean) => {
                *value = clean;
                true
            }
            None => false,
        }
    });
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
mod tests;
