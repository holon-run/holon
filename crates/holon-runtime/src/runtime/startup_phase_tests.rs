use super::observe_startup_phase;
use crate::startup::StartupObservation;
use anyhow::Result;
use std::{
    future::{pending, Future},
    pin::Pin,
    sync::{Arc, Mutex},
    task::{Context, Poll, Waker},
};

fn boxed_send<F: Future + Send>(future: Pin<Box<F>>) -> Pin<Box<F>> {
    future
}

struct DropProbe(Arc<Mutex<Vec<&'static str>>>);

impl Drop for DropProbe {
    fn drop(&mut self) {
        self.0.lock().unwrap().push("payload-dropped");
    }
}

#[test]
fn boxed_startup_phase_is_lazy_and_polls_payload_once() {
    for observed in [false, true] {
        let events = Arc::new(Mutex::new(Vec::new()));
        let hook_events = events.clone();
        let observation = StartupObservation::with_id("startup-test".to_string()).with_test_hook(
            Arc::new(move |_, phase| {
                assert_eq!(phase, "runtime.bootstrap.tasks");
                hook_events.lock().unwrap().push("hook");
                Box::pin(async { Ok(()) })
            }),
        );
        let mut future = boxed_send(observe_startup_phase(
            observed.then_some(&observation),
            "runtime.bootstrap.tasks",
            async {
                events.lock().unwrap().push("payload");
                Ok(42)
            },
        ));
        assert!(events.lock().unwrap().is_empty());
        let mut context = Context::from_waker(Waker::noop());
        assert!(matches!(
            future.as_mut().poll(&mut context),
            Poll::Ready(Ok(42))
        ));
        let expected = if observed {
            vec!["hook", "payload"]
        } else {
            vec!["payload"]
        };
        assert_eq!(*events.lock().unwrap(), expected);
    }
}

#[test]
fn boxed_startup_phase_hook_error_drops_unpolled_payload() {
    let events = Arc::new(Mutex::new(Vec::new()));
    let probe = DropProbe(events.clone());
    let observation =
        StartupObservation::with_id("startup-test".to_string()).with_test_hook(Arc::new(|_, _| {
            Box::pin(async { Err(anyhow::anyhow!("startup hook rejected")) })
        }));
    let payload_events = events.clone();
    let mut future = boxed_send(observe_startup_phase(
        Some(&observation),
        "runtime.bootstrap.tasks",
        async move {
            let _probe = probe;
            payload_events.lock().unwrap().push("payload");
            Ok(())
        },
    ));
    let mut context = Context::from_waker(Waker::noop());
    match future.as_mut().poll(&mut context) {
        Poll::Ready(Err(error)) => assert_eq!(error.to_string(), "startup hook rejected"),
        _ => panic!("expected startup hook error"),
    }
    drop(future);
    assert_eq!(*events.lock().unwrap(), vec!["payload-dropped"]);
}

#[test]
fn boxed_startup_phase_cancellation_drops_unpolled_payload() {
    let events = Arc::new(Mutex::new(Vec::new()));
    let probe = DropProbe(events.clone());
    let observation = StartupObservation::with_id("startup-test".to_string())
        .with_test_hook(Arc::new(|_, _| Box::pin(pending::<Result<()>>())));
    let payload_events = events.clone();
    let mut future = boxed_send(observe_startup_phase(
        Some(&observation),
        "runtime.bootstrap.tasks",
        async move {
            let _probe = probe;
            payload_events.lock().unwrap().push("payload");
            Ok(())
        },
    ));
    let mut context = Context::from_waker(Waker::noop());
    assert!(matches!(future.as_mut().poll(&mut context), Poll::Pending));
    drop(future);
    assert_eq!(*events.lock().unwrap(), vec!["payload-dropped"]);
}
