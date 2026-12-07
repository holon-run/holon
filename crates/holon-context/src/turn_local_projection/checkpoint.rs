//! Read-only checkpoint input and prompt construction for in-turn projection.

use crate::checkpoint_prompts::{
    build_delta_checkpoint_prompt, COMPACTION_BOUNDARY_FULL_PROGRESS_CHECKPOINT_PROMPT,
};

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TurnLocalCheckpointMode {
    Full,
    Delta,
}

impl TurnLocalCheckpointMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Delta => "delta",
        }
    }
}

#[derive(Debug, Clone)]
pub(super) struct TurnLocalCheckpointRequest {
    pub(super) request_id: Option<String>,
    pub(super) mode: TurnLocalCheckpointMode,
    pub(super) prompt: String,
    pub(super) previous_checkpoint_round: Option<usize>,
    pub(super) anchor_changed_since_checkpoint: bool,
    pub(super) anchor_generation: u64,
    pub(super) base_round: Option<usize>,
}

/// The latest checkpoint and the current anchor generation sampled by runtime.
#[derive(Default)]
pub struct TurnLocalCheckpointAnchor<'a> {
    pub anchor_generation: u64,
    pub latest: Option<TurnLocalCheckpointSnapshot<'a>>,
}

pub struct TurnLocalCheckpointSnapshot<'a> {
    pub response_round: Option<usize>,
    pub source_turn_index: Option<u64>,
    pub text: &'a str,
    pub anchor_generation: u64,
}

pub(super) fn build_turn_local_checkpoint_request(
    checkpoint_state: &TurnLocalCheckpointAnchor<'_>,
    request_id: Option<String>,
) -> TurnLocalCheckpointRequest {
    let Some(latest) = checkpoint_state.latest.as_ref() else {
        return TurnLocalCheckpointRequest {
            request_id,
            mode: TurnLocalCheckpointMode::Full,
            prompt: COMPACTION_BOUNDARY_FULL_PROGRESS_CHECKPOINT_PROMPT.to_string(),
            previous_checkpoint_round: None,
            anchor_changed_since_checkpoint: false,
            anchor_generation: checkpoint_state.anchor_generation,
            base_round: None,
        };
    };

    let base_round = latest.response_round;
    let anchor_changed_since_checkpoint =
        latest.anchor_generation != checkpoint_state.anchor_generation;
    if anchor_changed_since_checkpoint {
        TurnLocalCheckpointRequest {
            request_id,
            mode: TurnLocalCheckpointMode::Full,
            prompt: COMPACTION_BOUNDARY_FULL_PROGRESS_CHECKPOINT_PROMPT.to_string(),
            previous_checkpoint_round: base_round,
            anchor_changed_since_checkpoint,
            anchor_generation: checkpoint_state.anchor_generation,
            base_round,
        }
    } else {
        TurnLocalCheckpointRequest {
            request_id,
            mode: TurnLocalCheckpointMode::Delta,
            prompt: build_delta_checkpoint_prompt(
                latest.response_round,
                latest.source_turn_index,
                latest.text,
            ),
            previous_checkpoint_round: base_round,
            anchor_changed_since_checkpoint,
            anchor_generation: checkpoint_state.anchor_generation,
            base_round,
        }
    }
}
