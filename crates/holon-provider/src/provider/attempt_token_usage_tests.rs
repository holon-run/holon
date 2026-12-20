use super::*;

#[test]
fn normalizes_attempt_token_usage_by_transport() {
    // Expected: (uncached, cache read, cache write, total prompt, output, reasoning).
    for (case, usage, expected) in [
        (
            "gemini",
            AttemptTokenUsage::from_inclusive_input(5000, 1000, 0, 400 + 100, Some(100)),
            (4000, 1000, 0, 5000, 500, Some(100)),
        ),
        (
            "openai_chat",
            AttemptTokenUsage::from_inclusive_input(5000, 1000, 0, 800, Some(200)),
            (4000, 1000, 0, 5000, 800, Some(200)),
        ),
        (
            "anthropic",
            AttemptTokenUsage::from_exclusive_input(4000, 1000, 500, 300, None),
            (4000, 1000, 500, 5500, 300, None),
        ),
        (
            "inclusive_saturates",
            AttemptTokenUsage::from_inclusive_input(100, 500, 0, 10, None),
            (0, 500, 0, 500, 10, None),
        ),
    ] {
        assert_eq!(
            (
                usage.uncached_input_tokens,
                usage.cache_read_tokens,
                usage.cache_write_tokens,
                usage.prompt_total(),
                usage.output_tokens,
                usage.reasoning_tokens
            ),
            expected,
            "case={case}"
        );
    }
}

#[test]
fn failed_attempt_keeps_normalized_usage_and_cache() {
    // A failing response that still carried usage must retain cache and the
    // normalized view on the transport error (acceptance 5).
    let error = super::retry::provider_transport_error_with_evidence(
        ProviderFailureClassification {
            kind: ProviderFailureKind::EmptyResponse,
            disposition: RetryDisposition::Retryable,
        },
        None,
        None,
        None,
        Some(TokenUsage::new(5000, 500)),
        None,
        "empty response with usage",
    );
    let normalized = AttemptTokenUsage::from_inclusive_input(5000, 1000, 0, 500, Some(100));
    let cache = ProviderCacheUsage {
        read_input_tokens: 1000,
        creation_input_tokens: 0,
    };
    let error = set_provider_transport_usage_evidence(error, Some(cache), Some(normalized));

    assert_eq!(
        provider_error_cache_usage(&error).map(|cache| cache.read_input_tokens),
        Some(1000)
    );
    assert_eq!(
        provider_error_normalized_token_usage(&error).copied(),
        Some(normalized)
    );
}
