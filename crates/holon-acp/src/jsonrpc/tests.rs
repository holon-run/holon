use super::*;

#[test]
fn parses_request_notification_response_and_error() {
    let request =
        Frame::parse(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#).unwrap();
    assert!(matches!(request, Frame::Request { .. }));

    let notification =
        Frame::parse(r#"{"jsonrpc":"2.0","method":"session/update","params":{}}"#).unwrap();
    assert!(matches!(notification, Frame::Notification { .. }));

    let response = Frame::parse(r#"{"jsonrpc":"2.0","id":"a","result":{"ok":true}}"#).unwrap();
    assert!(matches!(response, Frame::Response { .. }));

    let error =
        Frame::parse(r#"{"jsonrpc":"2.0","id":2,"error":{"code":-32002,"message":"missing"}}"#)
            .unwrap();
    match error {
        Frame::Error { error, .. } => assert_eq!(error.code, -32002),
        other => panic!("unexpected frame: {other:?}"),
    }
}

#[test]
fn rejects_invalid_version_and_shapes() {
    assert!(Frame::parse(r#"{"jsonrpc":"1.0","id":1,"result":{}}"#).is_err());
    assert!(Frame::parse(r#"{"jsonrpc":"2.0","id":1}"#).is_err());
    assert!(Frame::parse("[]").is_err());
}

#[test]
fn round_trips_frames_through_single_lines() {
    let frames = [
        Frame::Request {
            id: RpcId::Number(7),
            method: "session/new".into(),
            params: Some(json!({"cwd": "/workspace"})),
        },
        Frame::Response {
            id: RpcId::String("abc".into()),
            result: json!({"stopReason": "end_turn"}),
        },
        Frame::Error {
            id: RpcId::Number(9),
            error: RpcError::new(-32000, "Authentication required"),
        },
    ];
    for frame in frames {
        let line = frame.to_line().unwrap();
        assert!(!line.contains('\n'));
        Frame::parse(&line).unwrap();
    }
}
