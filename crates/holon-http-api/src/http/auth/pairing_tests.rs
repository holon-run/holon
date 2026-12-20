use super::*;

#[test]
fn native_pkce_rejects_explicit_downgrade() {
    assert!(validate_native_pkce_method(None).is_ok());
    assert!(validate_native_pkce_method(Some("S256")).is_ok());
    for method in ["plain", "", "s256", "unknown"] {
        assert_eq!(
            validate_native_pkce_method(Some(method)).unwrap_err().0,
            StatusCode::BAD_REQUEST
        );
    }
}

#[test]
fn ticket_is_single_use_expires_and_is_bounded() {
    let mut tickets = PairingTickets::default();
    let now = Utc::now();
    let (ticket, expiry) = tickets.issue(now).unwrap();
    assert_eq!(expiry, now + PAIRING_TTL);
    assert!(!tickets.expires.contains_key(&ticket));
    assert!(tickets.consume(&ticket, now));
    assert!(!tickets.consume(&ticket, now));

    let (expired, _) = tickets.issue(now).unwrap();
    assert!(!tickets.consume(&expired, now + PAIRING_TTL));
    for _ in 0..MAX_PAIRING_TICKETS {
        assert!(tickets.issue(now).is_some());
    }
    assert!(tickets.issue(now).is_none());
    assert!(tickets.issue(now + PAIRING_TTL).is_some());
}

#[test]
fn concurrent_redemption_has_only_one_winner() {
    let now = Utc::now();
    let mut tickets = PairingTickets::default();
    let (ticket, _) = tickets.issue(now).unwrap();
    let tickets = std::sync::Arc::new(std::sync::Mutex::new(tickets));
    let results = std::thread::scope(|scope| {
        let left = {
            let tickets = tickets.clone();
            let ticket = ticket.clone();
            scope.spawn(move || tickets.lock().unwrap().consume(&ticket, now))
        };
        let right = {
            let tickets = tickets.clone();
            scope.spawn(move || tickets.lock().unwrap().consume(&ticket, now))
        };
        (left.join().unwrap(), right.join().unwrap())
    });
    assert_ne!(results.0, results.1);
}
