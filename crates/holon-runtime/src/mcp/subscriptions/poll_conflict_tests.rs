use super::*;

#[test]
fn jitter_respects_floor_growth_and_saturation() {
    let mut low = PollConflictBackoff::default();
    let mut high = PollConflictBackoff::default();
    for upper in [2_000, 4_000, 8_000, 16_000, 32_000, 60_000, 60_000] {
        assert_eq!(low.next_delay(100, 0), Duration::from_secs(1));
        assert_eq!(high.next_delay(100, u32::MAX), Duration::from_millis(upper));
    }
    assert_eq!(
        PollConflictBackoff::default().next_delay(3_000, u32::MAX),
        Duration::from_secs(6)
    );
    for (min, expected) in [(0, 60_000), (90_000, 90_000), (u64::MAX, u64::MAX)] {
        let mut saturated = PollConflictBackoff(u32::MAX);
        assert_eq!(
            saturated.next_delay(min, u32::MAX),
            Duration::from_millis(expected)
        );
    }
}

#[tokio::test(start_paused = true)]
async fn cooldown_is_independent_cancellable_and_resettable() {
    use futures_util::poll;
    use std::{pin::pin, task::Poll};
    use tokio::time::advance;

    let cancel = CancellationToken::new();
    let mut conflict = PollConflictBackoff::default();
    let mut first = pin!(sleep_or_cancel(
        conflict.next_delay(100, u32::MAX),
        None,
        &cancel
    ));
    let mut other = pin!(sleep_or_cancel(Duration::from_secs(1), None, &cancel));
    assert!(poll!(first.as_mut()).is_pending());
    assert!(poll!(other.as_mut()).is_pending());
    advance(Duration::from_secs(1)).await;
    assert_eq!(poll!(other.as_mut()), Poll::Ready(false));
    assert!(poll!(first.as_mut()).is_pending());
    advance(Duration::from_secs(1)).await;
    assert_eq!(poll!(first.as_mut()), Poll::Ready(false));

    let mut retry = pin!(sleep_or_cancel(
        conflict.next_delay(100, u32::MAX),
        None,
        &cancel
    ));
    assert!(poll!(retry.as_mut()).is_pending());
    advance(Duration::from_secs(2)).await;
    assert!(poll!(retry.as_mut()).is_pending());
    cancel.cancel();
    assert_eq!(poll!(retry.as_mut()), Poll::Ready(true));

    // The worker discards the streak after committing a successful page.
    conflict = PollConflictBackoff::default();
    assert_eq!(conflict.next_delay(100, u32::MAX), Duration::from_secs(2));
}
