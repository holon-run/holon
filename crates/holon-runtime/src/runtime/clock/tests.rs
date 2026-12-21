use super::*;
use std::task::{Context, Poll, Waker};

fn clock() -> TestClock {
    TestClock::new(DateTime::from_timestamp(1_700_000_000, 0).unwrap())
}

// Poll explicitly so paused Tokio cannot skip ahead to a stale deadline.
fn poll_sleep(sleep: &mut (impl Future<Output = ()> + Unpin)) -> Poll<()> {
    Pin::new(sleep).poll(&mut Context::from_waker(Waker::noop()))
}

#[tokio::test(start_paused = true)]
async fn sleep_rechecks_wall_clock_after_suspend() {
    let clock = clock();
    let mut sleep = clock.sleep_until(clock.now() + chrono::Duration::hours(24));
    assert!(poll_sleep(&mut sleep).is_pending());

    clock.advance(Duration::from_secs(3 * 24 * 60 * 60));
    tokio::time::advance(Duration::from_secs(29)).await;
    assert!(poll_sleep(&mut sleep).is_pending());
    tokio::time::advance(Duration::from_secs(1)).await;
    assert!(poll_sleep(&mut sleep).is_ready());
}

#[tokio::test(start_paused = true)]
async fn sleep_does_not_finish_after_wall_clock_moves_backward() {
    let clock = clock();
    let start = clock.now();
    let mut sleep = clock.sleep_until(start + chrono::Duration::seconds(5));
    assert!(poll_sleep(&mut sleep).is_pending());

    *clock.now.lock().unwrap() = start - chrono::Duration::seconds(10);
    tokio::time::advance(Duration::from_secs(5)).await;
    assert!(poll_sleep(&mut sleep).is_pending());

    clock.advance(Duration::from_secs(14));
    tokio::time::advance(Duration::from_secs(14)).await;
    assert!(poll_sleep(&mut sleep).is_pending());
    clock.advance(Duration::from_secs(1));
    tokio::time::advance(Duration::from_secs(1)).await;
    assert!(poll_sleep(&mut sleep).is_ready());
}

#[tokio::test(start_paused = true)]
async fn sleep_preserves_short_deadlines() {
    let clock = clock();
    let mut sleep = clock.sleep_until(clock.now() + chrono::Duration::milliseconds(10));
    assert!(poll_sleep(&mut sleep).is_pending());
    clock.advance(Duration::from_millis(9));
    tokio::time::advance(Duration::from_millis(9)).await;
    assert!(poll_sleep(&mut sleep).is_pending());
    clock.advance(Duration::from_millis(1));
    tokio::time::advance(Duration::from_millis(1)).await;
    assert!(poll_sleep(&mut sleep).is_ready());
}

#[tokio::test(start_paused = true)]
async fn sleep_preserves_long_deadlines() {
    let clock = clock();
    let mut sleep = clock.sleep_until(clock.now() + chrono::Duration::seconds(120));
    assert!(poll_sleep(&mut sleep).is_pending());
    for step in 1..=4 {
        clock.advance(Duration::from_secs(30));
        tokio::time::advance(Duration::from_secs(30)).await;
        assert_eq!(poll_sleep(&mut sleep).is_ready(), step == 4);
    }
}

#[tokio::test(start_paused = true)]
async fn sleep_finishes_immediately_for_due_and_overdue_deadlines() {
    let clock = clock();
    for deadline in [clock.now(), clock.now() - chrono::Duration::days(1)] {
        assert!(poll_sleep(&mut clock.sleep_until(deadline)).is_ready());
    }
}
