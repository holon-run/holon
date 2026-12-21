use super::*;
use crate::{
    runtime::scheduler::{AutonomousContinuationSnapshotIdentity, SemanticCandidateSelectionHook},
    types::{AgentStatus, WorkReactivationMode},
};
use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    sync::mpsc,
    thread,
};

fn test_context() -> AutonomousContinuationSelectionContext {
    let candidates = vec![
        AutonomousContinuationCandidate {
            work_item_id: "active".into(),
            work_item_revision: 3,
            work_item_generation: Some(7),
            reactivation_mode: WorkReactivationMode::ContinueActive,
        },
        AutonomousContinuationCandidate {
            work_item_id: "queued".into(),
            work_item_revision: 5,
            work_item_generation: Some(2),
            reactivation_mode: WorkReactivationMode::ActivateQueued,
        },
    ];
    AutonomousContinuationSelectionContext {
        snapshot_identity: AutonomousContinuationSnapshotIdentity {
            agent_id: "default".into(),
            status: AgentStatus::AwakeIdle,
            queue_len: 2,
            active_run_id: Some("run-1".into()),
            candidates: candidates.clone(),
        },
        baseline: candidates[0].clone(),
        candidates,
    }
}

#[test]
fn maps_provider_failures_to_stable_hook_error_kinds() {
    let cases = [
        (
            DecisionError::Cancelled,
            SemanticCandidateSelectionHookErrorKind::Cancelled,
        ),
        (
            DecisionError::DeadlineExceeded,
            SemanticCandidateSelectionHookErrorKind::Timeout,
        ),
        (
            DecisionError::ResourceExhausted("response".into()),
            SemanticCandidateSelectionHookErrorKind::ResourceExhausted,
        ),
        (
            DecisionError::InvalidResponse("json".into()),
            SemanticCandidateSelectionHookErrorKind::MalformedResponse,
        ),
        (
            DecisionError::Serialization("json".into()),
            SemanticCandidateSelectionHookErrorKind::MalformedResponse,
        ),
        (
            DecisionError::InvalidRequest("request".into()),
            SemanticCandidateSelectionHookErrorKind::Unknown,
        ),
        (
            DecisionError::Provider("503".into()),
            SemanticCandidateSelectionHookErrorKind::ProviderError,
        ),
        (
            DecisionError::Transport("connection".into()),
            SemanticCandidateSelectionHookErrorKind::ProviderError,
        ),
    ];
    for (error, expected) in cases {
        assert_eq!(map_decision_error(error).kind, expected);
    }
}

fn read_request(stream: &mut TcpStream) -> String {
    let mut bytes = Vec::new();
    let mut chunk = [0_u8; 4096];
    let header_end;
    loop {
        let count = stream.read(&mut chunk).expect("request");
        assert!(count > 0, "request closed before headers");
        bytes.extend_from_slice(&chunk[..count]);
        if let Some(position) = bytes.windows(4).position(|window| window == b"\r\n\r\n") {
            header_end = position + 4;
            break;
        }
    }
    let headers = String::from_utf8_lossy(&bytes[..header_end]);
    let content_length = headers
        .lines()
        .find_map(|line| line.strip_prefix("Content-Length: "))
        .and_then(|value| value.trim().parse::<usize>().ok())
        .unwrap_or_default();
    while bytes.len() < header_end + content_length {
        let count = stream.read(&mut chunk).expect("request body");
        assert!(count > 0, "request closed before body");
        bytes.extend_from_slice(&chunk[..count]);
    }
    String::from_utf8(bytes).expect("utf8 request")
}

fn serve_one(listener: TcpListener, response: String, captured: mpsc::Sender<String>) {
    let (mut stream, _) = listener.accept().expect("connection");
    let request = read_request(&mut stream);
    captured.send(request).expect("capture request");
    let wire = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            response.len(),
            response
        );
    stream.write_all(wire.as_bytes()).expect("response");
}

#[test]
fn calls_openai_adapter_and_returns_bounded_candidate() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("listener");
    let endpoint = format!("http://{}", listener.local_addr().expect("address"));
    let response_content = json!({
        "schema_version": SCHEMA_VERSION,
        "outcome": {
            "kind": "select",
            "value": {
                "work_item_id": "queued",
                "work_item_revision": 5,
                "work_item_generation": 2,
                "reactivation_mode": "activate_queued"
            }
        },
        "confidence": 0.91,
        "evidence": [],
        "provenance": {
            "provider": "mock-openai",
            "model": "mock-model"
        }
    })
    .to_string();
    let response = json!({
        "choices": [{
            "message": { "content": response_content }
        }]
    })
    .to_string();
    let (captured_tx, captured_rx) = mpsc::channel();
    let server = thread::spawn(move || serve_one(listener, response, captured_tx));
    let hook = OpenAiSemanticCandidateSelectionHook::new(OpenAiConfig::new(endpoint, "mock-model"))
        .expect("provider");

    let context = test_context();
    let result = SemanticCandidateSelectionHook::select_autonomous_continuation(&hook, &context)
        .expect("hook result");
    let request = captured_rx.recv().expect("captured request");
    server.join().expect("server");

    assert!(request.contains(SCHEMA));
    match result {
        SemanticCandidateSelectionHookResult::Propose(proposal) => {
            assert_eq!(proposal.candidate.work_item_id, "queued");
            assert_eq!(
                proposal.candidate.reactivation_mode,
                WorkReactivationMode::ActivateQueued
            );
        }
        SemanticCandidateSelectionHookResult::Abstain => panic!("expected proposal"),
    }
}

#[test]
fn executor_cancels_provider_after_deadline() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("listener");
    let endpoint = format!("http://{}", listener.local_addr().expect("address"));
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("connection");
        let mut request_byte = [0_u8; 1];
        stream.read_exact(&mut request_byte).expect("request");
        thread::sleep(Duration::from_millis(100));
    });

    let provider = OpenAiProvider::new(
        OpenAiConfig::new(endpoint, "mock-model").with_timeout(Duration::from_secs(1)),
    )
    .expect("provider");
    let executor = DecisionExecutor::new(Box::new(provider), Duration::from_millis(20), 1, 1);
    let request = DecisionRequest {
        request_id: "deadline-test".into(),
        input: json!({}),
        candidates: vec![json!({"work_item_id": "queued"})],
        schema: SCHEMA.into(),
        schema_version: SCHEMA_VERSION.into(),
        metadata: BTreeMap::new(),
        deadline_ms: Some(20),
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let result = runtime.block_on(executor.decide(request));

    assert!(matches!(result, Err(DecisionError::DeadlineExceeded)));
    server.join().expect("server");
}
