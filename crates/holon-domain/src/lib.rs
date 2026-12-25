//! Shared domain values used across Holon layers.

#![forbid(unsafe_code)]

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub mod calendar;
pub mod closure;
pub mod continuation;
pub mod conversation;
pub mod decision_telemetry;
pub mod deletion_failure;
pub mod diagnostics;
pub mod episode_memory;
pub mod execution_protocol;
pub mod execution_types;
pub mod ids;
pub mod model_values;
pub mod private_fs;
pub mod provider_events;
pub mod runtime_event;
pub mod runtime_ref;
pub mod scheduler;
pub mod timezone;
pub mod token_estimate;

mod agent;
mod agent_observation;
pub mod agent_records;
mod audit;
mod brief;
mod context_config;
#[cfg(feature = "error-sanitization")]
mod error_sanitization;
mod image_contract;
mod input;
pub mod input_mutation_receipt;
mod instructions;
mod language;
mod media;
mod memory;
mod message;
mod model;
mod operator;
mod provider_input;
mod provider_timeouts;
mod runtime_error;
mod serde_helpers;
mod skills;
mod state;
mod task;
pub mod task_generation;
pub mod task_result_settlement;
pub mod task_transition;
mod templates;
mod tool;
mod tool_error;
pub mod tool_names;
mod trace;
mod transcript;
mod turn;
mod wake;
pub mod wake_matching;
mod wire;
pub mod work_item;
pub mod work_item_scheduling;
mod workspace;
mod workspace_identity;
mod workspace_reconciliation;

pub use agent::*;
pub use agent_observation::*;
pub use agent_records::*;
pub use audit::*;
pub use brief::*;
pub use context_config::{ContextBudgetOverrides, ContextConfig};
#[cfg(feature = "error-sanitization")]
pub use error_sanitization::sanitize_runtime_error_text;
pub use execution_types::{
    WorkspaceCapabilities, WorkspaceEffectiveAccess, WorkspaceServerSemantics,
    WorkspaceUsageIntent, WORKSPACE_CONCURRENT_WRITE_WARNING,
    WORKSPACE_EXCLUSIVITY_REMOVED_GUIDANCE,
};
pub use input::*;
pub use instructions::*;
pub use language::*;
pub use memory::*;
pub use message::*;
pub use model::*;
pub use model_values::{
    default_openai_remote_compaction_trigger_estimated_tokens,
    default_openai_remote_local_fallback_trigger_estimated_tokens,
};
pub use operator::*;
pub use provider_events::*;
pub use provider_input::*;
pub use provider_timeouts::*;
pub use runtime_error::*;
pub use skills::*;
pub use state::*;
pub use task::*;
pub use templates::*;
pub use tool::*;
pub use transcript::*;
pub use turn::*;
pub use wake::*;
pub use work_item::*;
pub use workspace::*;
pub use workspace_identity::*;
pub use workspace_reconciliation::*;

pub use image_contract::{
    parse_image_dimensions, ImageConversionMetadata, ImageGenerationApi, ImageGenerationContract,
    ImageGenerationParameterError, ImageGenerationParameters, ImageParameterContract,
    ImageParameterSupport, ImageSizeConstraints, ResolvedImageGenerationParameters,
};
pub use media::*;
pub use tool_error::ToolError;
pub use trace::{TraceContext, TraceContextError};
pub use wire::*;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
pub struct TurnKey {
    pub turn_index: u64,
    pub turn_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
pub struct ActivityKey {
    pub event_seq: u64,
    pub activity_id: String,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ContinuationTriggerKind {
    OperatorInput,
    TaskResult,
    ExternalEvent,
    TimerFire,
    InternalFollowup,
    SystemTick,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MessageKind {
    OperatorPrompt,
    ChannelEvent,
    WebhookEvent,
    CallbackEvent,
    TimerTick,
    SystemTick,
    TaskResult,
    TaskStatus,
    Control,
    BriefAck,
    BriefResult,
    InternalFollowup,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TurnTerminalKind {
    Completed,
    Aborted,
    Interrupted,
    BaselineOverBudget,
    DeferredToFallback,
    ProviderFailedNeedsRecovery,
}

impl TurnTerminalKind {
    pub fn is_failure(self) -> bool {
        !matches!(self, Self::Completed)
    }
}

#[cfg(test)]
mod tests;
