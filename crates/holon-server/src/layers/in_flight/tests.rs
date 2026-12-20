use super::*;

#[test]
fn token_returns_exactly_once() {
    let counter = Arc::new(AtomicUsize::new(0));
    let token = InFlightToken::accept(counter.clone());
    assert_eq!(counter.load(Ordering::Relaxed), 1);
    assert_eq!(token.accepted_in_flight, 1);

    assert_eq!(token.return_once(), Some(0));
    assert_eq!(counter.load(Ordering::Relaxed), 0);

    // A second return must not push the counter negative or decrement an
    // unrelated request that is still in flight.
    assert_eq!(token.return_once(), None);
    assert_eq!(counter.load(Ordering::Relaxed), 0);
}

#[test]
fn two_requests_return_independently() {
    let counter = Arc::new(AtomicUsize::new(5));
    let first = InFlightToken::accept(counter.clone());
    let second = InFlightToken::accept(counter.clone());
    assert_eq!(counter.load(Ordering::Relaxed), 7);
    assert_eq!(first.accepted_in_flight, 6);
    assert_eq!(second.accepted_in_flight, 7);

    // Cancelling one request returns only its own unit: B+2 -> B+1.
    assert_eq!(first.return_once(), Some(6));
    assert_eq!(counter.load(Ordering::Relaxed), 6);
    // Finishing the other request returns the remaining unit: B+1 -> B.
    assert_eq!(second.return_once(), Some(5));
    assert_eq!(counter.load(Ordering::Relaxed), 5);
}

#[test]
fn dropping_guard_returns_unit_once() {
    let counter = Arc::new(AtomicUsize::new(0));
    let token = InFlightToken::accept(counter.clone());
    {
        let _guard = InFlightGuard {
            token: token.clone(),
        };
        assert_eq!(counter.load(Ordering::Relaxed), 1);
    }
    assert_eq!(counter.load(Ordering::Relaxed), 0);

    // A later guard drop is a no-op, so the counter stays at zero.
    {
        let _guard = InFlightGuard {
            token: token.clone(),
        };
    }
    assert_eq!(counter.load(Ordering::Relaxed), 0);
}

#[test]
fn explicit_return_prevents_double_decrement_on_drop() {
    let counter = Arc::new(AtomicUsize::new(0));
    let token = InFlightToken::accept(counter.clone());
    let guard = InFlightGuard {
        token: token.clone(),
    };
    assert_eq!(token.return_once(), Some(0));
    drop(guard);
    assert_eq!(counter.load(Ordering::Relaxed), 0);
}
