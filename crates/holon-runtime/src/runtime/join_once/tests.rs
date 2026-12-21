use super::*;
use std::time::Duration;

#[tokio::test]
async fn awaiting_delivers_task_output() {
    let joined = JoinOnce::new(tokio::spawn(async { 41 + 1 })).await;
    assert_eq!(joined.unwrap(), 42);
}

#[tokio::test]
async fn aborting_before_await_reports_cancellation() {
    let wrapper = JoinOnce::new(tokio::spawn(async {
        tokio::time::sleep(Duration::from_secs(60)).await;
    }));
    wrapper.abort();
    let error = wrapper.await.unwrap_err();
    assert!(error.is_cancelled());
}

#[tokio::test]
async fn polling_after_completion_returns_pending_instead_of_panicking() {
    // The original #4697 panic came from re-polling a completed tokio
    // JoinHandle. A JoinOnce that already delivered its result must
    // degrade to Pending instead of panicking.
    let mut wrapper = JoinOnce::new(tokio::spawn(async { () }));
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let mut context = Context::from_waker(Waker::noop());
            if Pin::new(&mut wrapper).poll(&mut context).is_ready() {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("wrapper should complete");

    let mut context = Context::from_waker(Waker::noop());
    // Second poll after completion: must not panic.
    let second = Pin::new(&mut wrapper).poll(&mut context);
    assert!(second.is_pending());
}

#[tokio::test]
async fn poll_finished_consumes_result_once() {
    let mut wrapper = JoinOnce::new(tokio::spawn(async { 7 }));
    tokio::time::timeout(Duration::from_secs(5), async {
        while !wrapper.is_finished() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("task should finish");
    assert!(wrapper.is_finished());
    assert_eq!(wrapper.poll_finished().unwrap().unwrap(), 7);
    // Consumed: further polls report nothing instead of re-polling.
    assert!(!wrapper.is_finished());
    assert!(wrapper.poll_finished().is_none());
}

#[tokio::test]
async fn a_cancelled_drainer_leaves_the_pending_handle_to_the_next_one() {
    // Registry slots keep the wrapper while a drainer is cancelled, so
    // the next drainer continues awaiting the same handle.
    let mut wrapper = JoinOnce::new(tokio::spawn(async {
        tokio::time::sleep(Duration::from_millis(20)).await;
        "done"
    }));
    let mut context = Context::from_waker(Waker::noop());
    // First drainer polls once and is cancelled while pending.
    assert!(Pin::new(&mut wrapper).poll(&mut context).is_pending());
    // The second drainer takes over and completes.
    let result = tokio::time::timeout(Duration::from_secs(5), &mut wrapper)
        .await
        .expect("second drainer should finish");
    assert_eq!(result.unwrap(), "done");
}
