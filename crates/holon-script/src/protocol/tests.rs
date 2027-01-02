use super::*;
use serde_json::json;
use std::io::Cursor;

#[test]
fn frame_codec_round_trips_and_never_leaks_malformed_payload_markers() {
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
    let written = write_bounded_frame(&mut wire, &frame, limits.step_frame_max_bytes()).unwrap();
    assert!(written > 10);

    let mut cursor = Cursor::new(&wire);
    let decoded: WorkerToHostFrame =
        read_bounded_frame(&mut cursor, limits.step_frame_max_bytes()).unwrap();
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

    // Malformed JSON body with an unknown enum variant marker must NOT leak the marker string!
    let secret_body = br#"{"event":"SECRET_WIRE_MARKER_999"}"#;
    let mut bad_frame = (secret_body.len() as u32).to_be_bytes().to_vec();
    bad_frame.extend_from_slice(secret_body);
    let err_malformed =
        read_bounded_frame::<_, WorkerToHostFrame>(&mut Cursor::new(&bad_frame), 4096).unwrap_err();
    assert!(matches!(err_malformed, ProtocolError::MalformedJson { .. }));
    let rendered = format!("{:?} {}", err_malformed, err_malformed);
    assert!(
        !rendered.contains("SECRET_WIRE_MARKER_999"),
        "MalformedJson error leaked raw wire content: {}",
        rendered
    );
}

#[test]
fn bootstrap_frame_accommodates_max_program_plus_max_input_without_relaxing_item_limits() {
    let limits = ScriptLimits::default();
    // 60 KiB source with newlines/quotes + 240 KiB input (both legal individually)
    let source = format!(
        "export function* main(self, input) {{\n  const tag = \"{}\";\n  return tag.length + input.blob.length;\n}}\n",
        "s".repeat(60 * 1024)
    );
    let input = json!({ "blob": "a".repeat(240 * 1024) });
    assert!(source.len() <= limits.max_program_bytes);
    assert!(validate_value_bounds(&input, &limits).is_ok());

    let start_frame = HostToWorkerFrame::StartTurn {
        execution_id: "turn_exec_1".to_string(),
        request_nonce: "0123456789abcdef".to_string(),
        source,
        input,
        limits: limits.clone(),
    };

    let encoded = encode_bounded_frame(&start_frame, limits.bootstrap_frame_max_bytes())
        .expect("encode StartTurn");
    assert!(encoded.len() > limits.step_frame_max_bytes());
    assert!(encoded.len() <= limits.bootstrap_frame_max_bytes());
}

#[test]
fn request_and_value_bounds_enforce_depth_size_and_controlled_error_codes() {
    let mut limits = ScriptLimits::default();
    limits.max_json_depth = 4;
    limits.max_payload_bytes = 256;

    let deep = json!([[[[["too_deep"]]]]]);
    assert_eq!(
        validate_value_bounds(&deep, &limits),
        Err(ProtocolError::DepthExceeded { max: 4 })
    );

    let large = json!({ "data": "x".repeat(300) });
    assert!(matches!(
        validate_value_bounds(&large, &limits),
        Err(ProtocolError::PayloadTooLarge { .. })
    ));

    let bad_name = ScriptRequest::Tool {
        name: "bad tool/SECRET_MARKER".to_string(),
        args: json!({}),
    };
    let name_err = bad_name.validate(&limits).unwrap_err();
    assert_eq!(
        name_err,
        ProtocolError::InvalidRequest(InvalidRequestCode::InvalidToolName)
    );
    assert!(!format!("{:?} {}", name_err, name_err).contains("SECRET_MARKER"));

    let bad_args = ScriptRequest::Tool {
        name: "ListItems".to_string(),
        args: json!(["not_an_object"]),
    };
    assert_eq!(
        bad_args.validate(&limits),
        Err(ProtocolError::InvalidRequest(
            InvalidRequestCode::NonObjectToolArgs
        ))
    );
}
