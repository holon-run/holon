//! Tool contracts and the runtime-owned state returned from tool execution.

pub(crate) use holon_tools::spec::{
    AwaitCompletionReportDirective, AwaitWaitReportDirective, ExecCommandStreamCapture,
    ExternalCommandAttempt, ExternalCommandRegistrationFailed, ModelRenderPayload,
    ToolLoopDirective,
};
pub use holon_tools::spec::{
    CompletionReportCandidate, ToolCall, ToolExecutionContext, ToolFreeformGrammar,
    ToolInputCoercion, ToolResultEnvelope, ToolResultStatus, ToolSpec,
};

/// Deferred commits that the runtime must keep alive.
#[derive(Debug, Clone, Default)]
pub struct RuntimeToolState {
    pub(crate) prepared_work_item_completion:
        Option<Box<crate::runtime::PreparedWorkItemCompletion>>,
    pub(crate) prepared_wait_for: Option<Box<crate::runtime::PreparedWaitForSettlement>>,
}

pub type ToolResult = holon_tools::spec::ToolOutcome<RuntimeToolState>;
