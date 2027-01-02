use super::*;
use serde_json::json;
use std::io::Cursor;

#[test]
fn frame_codec_round_trips_valid_frames_and_rejects_oversized_or_malformed_headers() {
    let limits = ScriptLimits::default();
    let frame = WorkerToHostFrame::Completed {
        execution_id: "exec_1".to_string(),
        worker_pid: 1234,
        total_yields: 2,
        value: json!({ "status": "ok" }),
        quickjs_init_us: 200,
        step_js_us: 50,
        cumulative_js_us: 150,
        quickjs_heap_bytes: 65536,
    };

    let mut wire = Vec::new();
    let written = write_bounded_frame(&mut wire, &frame, limits.max_frame_bytes).unwrap();
    assert!(written > 10);

    let mut cursor = Cursor::new(&wire);
    let decoded: WorkerToHostFrame =
        read_bounded_frame(&mut cursor, limits.max_frame_bytes).unwrap();
    match decoded {
        WorkerToHostFrame::Completed {
            execution_id,
            total_yields,
            value,
            ..
        } => {
            assert_eq!(execution_id, "exec_1");
            assert_eq!(total_yields, 2);
            assert_eq!(value, json!({ "status": "ok" }));
        }
        other => panic!("unexpected decoded frame: {:?}", other),
    }

    // Zero-length frame header rejected before allocation
    let zero_hdr = 0u32.to_be_bytes();
    let err_zero =
        read_bounded_frame::<_, WorkerToHostFrame>(&mut Cursor::new(&zero_hdr), 1024).unwrap_err();
    assert_eq!(
        err_zero,
        ProtocolError::FrameSizeOutOfBounds {
            length: 0,
            max: 1024
        }
    );

    // 1 GiB rogue header rejected after reading just 4 bytes without allocating 1 GiB
    let huge_hdr = (1024u32 * 1024 * 1024).to_be_bytes();
    let err_huge =
        read_bounded_frame::<_, WorkerToHostFrame>(&mut Cursor::new(&huge_hdr), 4096).unwrap_err();
    assert_eq!(
        err_huge,
        ProtocolError::FrameSizeOutOfBounds {
            length: 1024 * 1024 * 1024,
            max: 4096
        }
    );

    // Malformed JSON body inside valid length header rejected cleanly
    let bad_body = b"{not_valid_json";
    let mut bad_frame = (bad_body.len() as u32).to_be_bytes().to_vec();
    bad_frame.extend_from_slice(bad_body);
    let err_malformed =
        read_bounded_frame::<_, WorkerToHostFrame>(&mut Cursor::new(&bad_frame), 4096).unwrap_err();
    assert!(matches!(err_malformed, ProtocolError::MalformedJson(_)));
}

#[test]
fn request_and_value_bounds_enforce_depth_size_and_tool_shapes() {
    let mut limits = ScriptLimits::default();
    limits.max_json_depth = 4;
    limits.max_payload_bytes = 256;

    // Nested depth 5 > 4 rejected
    let deep = json!([[[[["too_deep"]]]]]);
    assert_eq!(
        validate_value_bounds(&deep, &limits),
        Err(ProtocolError::DepthExceeded { max: 4 })
    );

    // Oversized payload > 256 bytes rejected
    let large = json!({ "data": "x".repeat(300) });
    assert!(matches!(
        validate_value_bounds(&large, &limits),
        Err(ProtocolError::PayloadTooLarge { .. })
    ));

    // Invalid tool names and non-object args rejected
    let bad_name = ScriptRequest::Tool {
        name: "bad tool/name".to_string(),
        args: json!({}),
    };
    assert!(matches!(
        bad_name.validate(&limits),
        Err(ProtocolError::InvalidRequest(_))
    ));

    let bad_args = ScriptRequest::Tool {
        name: "ListItems".to_string(),
        args: json!(["not_an_object"]),
    };
    assert!(matches!(
        bad_args.validate(&limits),
        Err(ProtocolError::InvalidRequest(_))
    ));

    let ok_req = ScriptRequest::Tool {
        name: "ListItems".to_string(),
        args: json!({ "limit": 10 }),
    };
    assert!(ok_req.validate(&limits).is_ok());
}
