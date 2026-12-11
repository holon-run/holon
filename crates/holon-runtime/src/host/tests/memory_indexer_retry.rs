use super::*;

#[test]
fn memory_indexer_retry_delay_stays_within_jittered_bounds() {
    for attempts in 0..12u32 {
        let delay = RuntimeHost::memory_indexer_retry_delay(attempts);
        let exponential_ms = 500u64.saturating_mul(1u64.checked_shl(attempts).unwrap_or(u64::MAX));
        let expected_ms = exponential_ms.min(30_000);
        assert!(
            delay.as_millis() as u64 >= expected_ms * 3 / 4,
            "attempt {attempts}: delay {:?} below lower bound {expected_ms}ms",
            delay
        );
        assert!(
            delay.as_millis() as u64 <= expected_ms * 5 / 4 + 1,
            "attempt {attempts}: delay {:?} above upper bound {expected_ms}ms",
            delay
        );
    }
}

#[test]
fn memory_indexer_rebuild_quarantine_triggers_on_threshold_multiples() {
    let threshold = RuntimeHost::MEMORY_INDEXER_REBUILD_AFTER_FAILED_ATTEMPTS;
    assert!(threshold > 0);
    for attempts in 0..threshold {
        assert!(!RuntimeHost::memory_indexer_should_request_rebuild(
            attempts
        ));
    }
    assert!(RuntimeHost::memory_indexer_should_request_rebuild(
        threshold
    ));
    assert!(!RuntimeHost::memory_indexer_should_request_rebuild(
        threshold + 1
    ));
    assert!(!RuntimeHost::memory_indexer_should_request_rebuild(
        threshold * 2 - 1
    ));
    assert!(RuntimeHost::memory_indexer_should_request_rebuild(
        threshold * 2
    ));
}
