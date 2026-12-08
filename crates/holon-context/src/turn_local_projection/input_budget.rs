use super::{
    estimate_projection_tokens, estimate_prompt_blocks_tokens, estimate_prompt_frame_tokens,
    estimate_text_tokens, estimate_tool_specs_tokens, ConversationMessage, ModelBlock,
    ProviderPromptFrame, ToolSpec,
};

/// Character-based projection budget; not the provider's JSON-byte admission estimate.
#[derive(Clone, Copy)]
pub struct ProjectionInputEstimate {
    pub original_tokens: usize,
    text_tokens: usize,
}

impl ProjectionInputEstimate {
    pub fn new(
        frame: &ProviderPromptFrame,
        conversation: &[ConversationMessage],
        tools: &[ToolSpec],
    ) -> Self {
        let original_tokens = estimate_projection_tokens(frame, conversation)
            .saturating_add(estimate_tool_specs_tokens(tools));
        let mut text_tokens = estimate_prompt_frame_tokens(frame);
        for message in conversation {
            text_tokens = text_tokens.saturating_add(match message {
                ConversationMessage::UserText(text)
                | ConversationMessage::UserImage { prompt: text, .. } => estimate_text_tokens(text),
                ConversationMessage::UserBlocks(blocks) => estimate_prompt_blocks_tokens(blocks),
                ConversationMessage::AssistantBlocks(blocks) => blocks
                    .iter()
                    .map(|block| match block {
                        ModelBlock::Text { text }
                        | ModelBlock::Thinking { text, .. }
                        | ModelBlock::ReasoningText { text } => estimate_text_tokens(text),
                        _ => 0,
                    })
                    .sum(),
                ConversationMessage::UserToolResults(results) => results
                    .iter()
                    .map(|result| estimate_text_tokens(&result.content))
                    .sum(),
            });
        }
        Self {
            original_tokens,
            text_tokens,
        }
    }

    pub fn estimate(self, sample: Option<TurnInputCalibration>) -> (usize, &'static str) {
        if let Some(sample) = sample {
            // The original estimate is additive: common items cancel. The
            // signed difference is added-item estimates minus removed-item estimates.
            let tokens = if self.original_tokens >= sample.original_tokens {
                sample
                    .actual_input_tokens
                    .saturating_add(self.original_tokens - sample.original_tokens)
            } else {
                sample
                    .actual_input_tokens
                    .saturating_sub(sample.original_tokens - self.original_tokens)
            };
            (tokens.max(self.original_tokens), "previous_actual_input")
        } else {
            // No provider tokenizer is identified by the projection contract.
            let extra = self.text_tokens.saturating_mul(3).div_ceil(10);
            (
                self.original_tokens.saturating_add(extra),
                "unknown_tokenizer_text_margin",
            )
        }
    }
}

#[derive(Clone, Copy)]
pub struct TurnInputCalibration {
    original_tokens: usize,
    actual_input_tokens: usize,
}

impl TurnInputCalibration {
    pub fn new(estimate: ProjectionInputEstimate, actual_input_tokens: usize) -> Self {
        Self {
            original_tokens: estimate.original_tokens,
            actual_input_tokens,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uses_actual_input_plus_signed_content_delta_without_relaxing_floor() {
        let previous = ProjectionInputEstimate {
            original_tokens: 7000,
            text_tokens: 6600,
        };
        let current = ProjectionInputEstimate {
            original_tokens: 7000 + 600 - 100,
            text_tokens: 7100,
        };
        assert_eq!(
            current
                .estimate(Some(TurnInputCalibration::new(previous, 8000)))
                .0,
            8500
        );
        assert_eq!(
            current
                .estimate(Some(TurnInputCalibration::new(previous, 6000)))
                .0,
            7500
        );
    }

    #[test]
    fn rounds_up_the_text_margin_without_inflating_structure() {
        let input = ProjectionInputEstimate {
            original_tokens: 301,
            text_tokens: 101,
        };
        assert_eq!(input.estimate(None), (332, "unknown_tokenizer_text_margin"));
    }
}
