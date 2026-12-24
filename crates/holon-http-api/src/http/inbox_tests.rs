use super::{read_webhook_body, Body, Bytes, InboxReadQuery, Json, StatusCode};

#[test]
fn ledger_query_preserves_omitted_cursor_on_get_and_defaults_to_ack_through_on_read_next() {
    let omitted = InboxReadQuery::default();
    assert_eq!(omitted.ledger_query(None).after_position, None);
    assert_eq!(omitted.ledger_query(Some(5)).after_position, Some(5));

    let explicit_zero = InboxReadQuery {
        after_position: Some(0),
        ..InboxReadQuery::default()
    };
    assert_eq!(explicit_zero.ledger_query(None).after_position, Some(0));
    assert_eq!(explicit_zero.ledger_query(Some(5)).after_position, Some(0));

    let explicit_nonzero = InboxReadQuery {
        after_position: Some(2),
        ..InboxReadQuery::default()
    };
    assert_eq!(explicit_nonzero.ledger_query(None).after_position, Some(2));
    assert_eq!(
        explicit_nonzero.ledger_query(Some(5)).after_position,
        Some(2)
    );
}

#[tokio::test]
async fn webhook_body_read_failure_is_not_payload_too_large() {
    let body = Body::from_stream(tokio_stream::iter([
        Ok(Bytes::from_static(b"abcd")),
        Err(std::io::Error::other("body interrupted")),
    ]));
    let (status, Json(error)) = read_webhook_body(body, 4).await.unwrap_err();
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_ne!(error["code"], "payload_too_large");
}
