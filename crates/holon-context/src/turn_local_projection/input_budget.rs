use super::{
    estimate_image_tokens, estimate_projection_tokens, estimate_tool_specs_tokens,
    ConversationMessage, ProviderPromptFrame, ToolSpec,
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
        // Only inline image reserves are non-textual; system prompt, messages,
        // tool definitions, tool calls, and tool results are all subject to
        // unknown-tokenizer and chat-template expansion when uncalibrated.
        let image_reserve_tokens: usize = conversation
            .iter()
            .map(|message| match message {
                ConversationMessage::UserImage { data_base64, .. } => {
                    estimate_image_tokens(data_base64)
                }
                _ => 0,
            })
            .sum();
        let text_tokens = original_tokens.saturating_sub(image_reserve_tokens);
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
mod tests;
