use super::*;
use crate::{
    provider::StubProvider,
    types::{
        AgentState, AuthorityClass, TaskKind, TaskRecord, TaskStatus, TimerRecord,
        ToolExecutionRecord, ToolExecutionStatus, WorkItemRecord, WorkItemState,
    },
};
use axum::{
    body::{to_bytes, Body},
    http::Request,
};
use tower::ServiceExt;

async fn request(
    state: &AppState,
    path: &str,
    expected_incarnation: Option<&str>,
) -> (StatusCode, HeaderMap, Value) {
    let mut builder = Request::builder().uri(path);
    if let Some(expected) = expected_incarnation {
        builder = builder.header("x-holon-expected-incarnation", expected);
    }
    let response = crate::http::router(state.clone())
        .oneshot(builder.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, headers, serde_json::from_slice(&bytes).unwrap())
}

#[tokio::test]
async fn active_state_inventory_and_explicit_history_use_separate_identity_fenced_reads() {
    use crate::types::TimerStatus;
    let home = tempfile::tempdir().unwrap();
    std::fs::write(
        home.path().join("config.json"),
        r#"{"model":{"default":"openai/gpt-5.4"}}"#,
    )
    .unwrap();
    let config = holon_runtime::test_env::load_fixture_config(home.path()).unwrap();
    let host =
        RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("unused"))).unwrap();
    host.create_named_agent("inventory", None).await.unwrap();
    host.unload_runtime("inventory").await;
    let mut current = None;
    let mut terminal_id = None;
    for (index, status) in [
        WorkItemState::Completed,
        WorkItemState::Completing,
        WorkItemState::Open,
        WorkItemState::Open,
    ]
    .into_iter()
    .enumerate()
    {
        let item = WorkItemRecord::new("inventory", format!("item-{index}"), status.clone());
        if status == WorkItemState::Completed {
            terminal_id = Some(item.id.clone());
        }
        if index == 3 {
            current = Some(item.id.clone());
        }
        host.runtime_db().work_items().insert_new(&item).unwrap();
    }
    let mut agent = AgentState::new("inventory");
    agent.current_work_item_id = current.clone();
    host.runtime_db()
        .agent_states()
        .upsert_for_fixture(&agent)
        .unwrap();
    let mut timers = Vec::new();
    for (index, status) in [
        TimerStatus::Active,
        TimerStatus::Completed,
        TimerStatus::Cancelled,
    ]
    .into_iter()
    .enumerate()
    {
        let timer: TimerRecord = serde_json::from_value(serde_json::json!({
            "id": format!("timer-{index}"), "agent_id": "inventory",
            "created_at": chrono::Utc::now(), "status": status,
            "duration_ms": 1000, "repeat": false
        }))
        .unwrap();
        timers.push(timer);
    }
    crate::runtime::http_test_support::seed_qualified_timers(host.runtime_db(), &agent, 1, &timers)
        .unwrap();
    let state = AppState::for_unix(host.clone());
    let (status, _, body) = request(&state, "/api/agents/inventory/state", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["active_work_item_count"], 3);
    assert_eq!(body["active_timer_count"], 1);
    assert_eq!(body["work_items"].as_array().unwrap().len(), 3);
    assert_eq!(body["work_items"][0]["id"].as_str(), current.as_deref());
    assert!(body["work_items"]
        .as_array()
        .unwrap()
        .iter()
        .all(|item| item["state"] != "completed"));
    assert_eq!(body["timers"].as_array().unwrap().len(), 1);
    assert_eq!(body["timers"][0]["id"], "timer-0");
    for (path, count) in [
        ("work-items?status=active", 3),
        ("work-items?status=terminal&limit=1", 1),
        ("timers?status=active&limit=1", 1),
        ("timers?status=terminal", 2),
    ] {
        let path = format!("/api/agents/inventory/{path}");
        let (status, headers, body) = request(&state, &path, Some("1")).await;
        assert_eq!(status, StatusCode::OK, "{path}: {body}");
        assert_eq!(headers["x-holon-agent-incarnation"], "1");
        assert_eq!(body.as_array().unwrap().len(), count);
        if path.contains("work-items?status=terminal") {
            assert_eq!(body[0]["id"].as_str(), terminal_id.as_deref());
        }
        let (status, _, _) = request(&state, &path, Some("2")).await;
        assert_eq!(status, StatusCode::CONFLICT);
    }
    let response = crate::http::router(state)
        .oneshot(
            Request::builder()
                .uri("/api/agents/inventory/work-items?status=bogus")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert!(host.try_get_loaded_runtime("inventory").await.is_none());
    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn terminal_work_item_history_detail_is_not_limited_by_the_queue_window() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(
        home.path().join("config.json"),
        r#"{"model":{"default":"openai/gpt-5.4"}}"#,
    )
    .unwrap();
    let config = holon_runtime::test_env::load_fixture_config(home.path()).unwrap();
    let host =
        RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("unused"))).unwrap();
    host.create_named_agent("history", None).await.unwrap();
    host.unload_runtime("history").await;
    let mut completed = WorkItemRecord::new("history", "old history", WorkItemState::Completed);
    completed.created_at -= chrono::Duration::days(1);
    completed.updated_at = completed.created_at;
    host.runtime_db()
        .work_items()
        .insert_new(&completed)
        .unwrap();
    for index in 0..128 {
        let item = WorkItemRecord::new(
            "history",
            format!("newer completing {index}"),
            WorkItemState::Completing,
        );
        host.runtime_db().work_items().insert_new(&item).unwrap();
    }
    let foreign = WorkItemRecord::new("other", "foreign history", WorkItemState::Completed);
    host.runtime_db().work_items().insert_new(&foreign).unwrap();
    let state = AppState::for_unix(host.clone());
    let (status, _, body) = request(
        &state,
        "/api/agents/history/work-items?status=terminal&limit=1",
        Some("1"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body[0]["id"], completed.id);
    let (status, _, body) = request(
        &state,
        "/api/agents/history/work-items?filter=completed&limit=1",
        Some("1"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body[0]["id"], completed.id);
    let path = format!("/api/agents/history/work-items/{}", completed.id);
    let (status, headers, body) = request(&state, &path, Some("1")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(headers["x-holon-agent-incarnation"], "1");
    assert_eq!(body["id"], completed.id);
    assert_eq!(body["state"], "completed");
    assert_eq!(body["scheduling_state"], "completed");
    assert_eq!(body["focus"], "completed");
    let (status, _, _) = request(&state, &path, Some("2")).await;
    assert_eq!(status, StatusCode::CONFLICT);
    for id in [foreign.id.as_str(), "missing"] {
        let (status, _, _) = request(
            &state,
            &format!("/api/agents/history/work-items/{id}"),
            Some("1"),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }
    assert!(host.try_get_loaded_runtime("history").await.is_none());
    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn work_item_details_preserve_scheduling_and_mixed_list_ranking() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(
        home.path().join("config.json"),
        r#"{"model":{"default":"openai/gpt-5.4"}}"#,
    )
    .unwrap();
    let config = holon_runtime::test_env::load_fixture_config(home.path()).unwrap();
    let host =
        RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("unused"))).unwrap();
    host.create_named_agent("scheduling", None).await.unwrap();
    host.unload_runtime("scheduling").await;
    let mut completing =
        WorkItemRecord::new("scheduling", "older completing", WorkItemState::Completing);
    completing.created_at -= chrono::Duration::days(1);
    completing.updated_at = completing.created_at;
    let completed = WorkItemRecord::new("scheduling", "newer completed", WorkItemState::Completed);
    for item in [&completing, &completed] {
        host.runtime_db().work_items().insert_new(item).unwrap();
    }
    let state = AppState::for_unix(host.clone());
    for query in ["limit=1", "status=all&limit=1"] {
        let (status, _, body) = request(
            &state,
            &format!("/api/agents/scheduling/work-items?{query}"),
            Some("1"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body.as_array().unwrap().len(), 1);
        assert_eq!(body[0]["id"], completing.id);
    }

    let current = WorkItemRecord::new("scheduling", "current", WorkItemState::Open);
    let mut noted = WorkItemRecord::new("scheduling", "descriptive blocker", WorkItemState::Open);
    noted.blocked_by = Some("manual dependency".into());
    let waiting = WorkItemRecord::new("scheduling", "waiting", WorkItemState::Open);
    for item in [&current, &noted, &waiting] {
        host.runtime_db().work_items().insert_new(item).unwrap();
    }
    let mut agent = AgentState::new("scheduling");
    agent.current_work_item_id = Some(current.id.clone());
    host.runtime_db()
        .agent_states()
        .upsert_for_fixture(&agent)
        .unwrap();
    let now = chrono::Utc::now();
    host.runtime_db()
        .wait_conditions()
        .upsert(&crate::types::WaitConditionRecord {
            id: "operator-wait".into(),
            agent_id: "scheduling".into(),
            work_item_id: Some(waiting.id.clone()),
            status: crate::types::WaitConditionStatus::Active,
            kind: crate::types::WaitConditionKind::Operator,
            source: None,
            subject_ref: None,
            waiting_for: "operator decision".into(),
            wake_sources: vec![crate::types::WakeSource::OperatorInput],
            continuation: None,
            created_at: now,
            updated_at: now,
            expires_at: None,
            resolved_at: None,
            cancelled_at: None,
            turn_id: None,
            trigger_message_id: None,
            triggered_at: None,
        })
        .unwrap();
    let (status, _, list) = request(
        &state,
        "/api/agents/scheduling/work-items?status=active",
        Some("1"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{list}");
    for (item, scheduling_state, focus) in [
        (&current, "runnable", "current"),
        (&noted, "runnable", "blocked"),
        (&waiting, "waiting_operator", "queued"),
        (&completing, "completing", "completing"),
        (&completed, "completed", "completed"),
    ] {
        let (status, headers, body) = request(
            &state,
            &format!("/api/agents/scheduling/work-items/{}", item.id),
            Some("1"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(headers["x-holon-agent-incarnation"], "1");
        assert_eq!(body["scheduling_state"], scheduling_state, "{body}");
        assert_eq!(body["focus"], focus, "{body}");
        assert!(!body["readiness"].is_null(), "{body}");
        if item.id == noted.id {
            assert_eq!(body["blocked_by"], "manual dependency");
            assert_eq!(body["readiness"], "runnable");
            assert_eq!(body["is_runnable"], true);
        }
        if item.id == waiting.id {
            assert_eq!(body["readiness"], "waiting_for_operator");
            assert_eq!(body["reason_code"], "active_operator_wait");
            assert_eq!(body["active_wait_conditions"][0]["id"], "operator-wait");
        }
        if item.state != WorkItemState::Completed {
            let summary = list
                .as_array()
                .unwrap()
                .iter()
                .find(|summary| summary["id"] == item.id)
                .unwrap();
            assert_eq!(&body, summary);
        }
    }
    assert!(host.try_get_loaded_runtime("scheduling").await.is_none());
    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn task_and_timer_list_http_incarnation_binding_preserves_legacy_and_recreation_isolation() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(
        home.path().join("config.json"),
        r#"{"model":{"default":"openai/gpt-5.4"}}"#,
    )
    .unwrap();
    let config = holon_runtime::test_env::load_fixture_config(home.path()).unwrap();
    let host = RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("done"))).unwrap();
    host.create_named_agent("list-agent", None).await.unwrap();
    host.unload_runtime("list-agent").await;
    let now = chrono::Utc::now();
    for index in 0..23 {
        let task: TaskRecord = serde_json::from_value(serde_json::json!({
            "id": format!("task-list-{index:02}"), "agent_id": "list-agent",
            "kind": "command_task", "status": if index == 0 { "running" } else { "completed" },
            "created_at": now, "updated_at": now, "summary": "original"
        }))
        .unwrap();
        host.runtime_db().tasks().upsert(&task).unwrap();
    }
    for index in 0..3 {
        let timer: TimerRecord = serde_json::from_value(serde_json::json!({
            "id": format!("timer-list-{index}"), "agent_id": "list-agent", "created_at": now,
            "duration_ms": 1000, "repeat": false, "summary": "original"
        }))
        .unwrap();
        host.runtime_db().timers().upsert(&timer).unwrap();
    }
    let storage = host.operator_agent_read_storage("list-agent").unwrap();
    let events_before = storage.read_recent_events(100).unwrap();
    let state = AppState::for_tcp(host.clone());
    let paths = [
        "/api/agents/list-agent/tasks",
        "/api/agents/list-agent/tasks?status=terminal&limit=100",
        "/api/agents/list-agent/timers",
        "/api/agents/list-agent/timers?limit=1",
    ];
    let task_dtos = |tasks: Vec<TaskRecord>| {
        serde_json::to_value(
            tasks
                .into_iter()
                .map(crate::http_dto::TaskRecordDto::from)
                .collect::<Vec<_>>(),
        )
        .unwrap()
    };
    let legacy = [
        task_dtos(storage.latest_active_task_records(50).unwrap()),
        task_dtos(
            storage
                .latest_terminal_task_records_for_agent("list-agent", 20)
                .unwrap(),
        ),
        serde_json::to_value(storage.read_recent_timers(50).unwrap()).unwrap(),
        serde_json::to_value(storage.read_recent_timers(1).unwrap()).unwrap(),
    ];
    assert_eq!(legacy[1].as_array().unwrap().len(), 20);
    assert_eq!(legacy[3].as_array().unwrap().len(), 1);
    for (path, legacy) in paths.iter().zip(&legacy) {
        for expected in [None, Some("1")] {
            let (status, headers, body) = request(&state, path, expected).await;
            assert_eq!(status, StatusCode::OK, "{path}");
            assert_eq!(headers["x-holon-agent-id"], "list-agent");
            assert_eq!(headers["x-holon-agent-incarnation"], "1");
            assert_eq!(&body, legacy, "legacy payload/order must not change");
        }
        for expected in ["2", "invalid", "0", "", "-1", "18446744073709551616"] {
            let (status, headers, body) = request(&state, path, Some(expected)).await;
            assert_eq!(status, StatusCode::CONFLICT, "{path}: {expected}");
            assert_eq!(body["code"], "conversation_identity_changed");
            assert_eq!(body["retryable"], false);
            assert!(!headers.contains_key("x-holon-agent-incarnation"));
        }
        let mut authenticated = state.clone();
        authenticated.require_control_token = true;
        assert_eq!(
            request(&authenticated, path, Some("invalid")).await.0,
            StatusCode::UNAUTHORIZED,
            "authentication must precede incarnation validation"
        );
    }
    assert_eq!(storage.read_recent_events(100).unwrap(), events_before);
    assert!(host.try_get_loaded_runtime("list-agent").await.is_none());
    host.runtime_db()
        .transaction(|tx| {
            tx.execute(
                "UPDATE agent_identities SET payload_json = json_set(payload_json, '$.incarnation', 2)
                 WHERE agent_id = 'list-agent'",
                [],
            )?;
            tx.execute(
                "UPDATE tasks SET payload_json =
                 json_set(payload_json, '$.summary', 'replacement-only')",
                [],
            )?;
            tx.execute(
                "UPDATE timers SET payload_json =
                 json_set(payload_json, '$.instruction', 'replacement-only',
                                        '$.summary', 'replacement-only')",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    for path in paths {
        let (status, _, body) = request(&state, path, Some("1")).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(body["code"], "conversation_identity_changed");
        assert!(!body.to_string().contains("replacement-only"));
        for expected in [None, Some("2")] {
            let (status, headers, body) = request(&state, path, expected).await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(headers["x-holon-agent-incarnation"], "2");
            assert!(body.to_string().contains("replacement-only"));
        }
    }
    assert!(host.try_get_loaded_runtime("list-agent").await.is_none());
}

#[tokio::test]
async fn work_queue_http_incarnation_binding_preserves_legacy_reads_without_runtime_or_writes() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(
        home.path().join("config.json"),
        r#"{"model":{"default":"openai/gpt-5.4"}}"#,
    )
    .unwrap();
    let config = holon_runtime::test_env::load_fixture_config(home.path()).unwrap();
    let host = RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("done"))).unwrap();
    host.create_named_agent("queue-agent", None).await.unwrap();
    host.unload_runtime("queue-agent").await;
    let item = WorkItemRecord::new("queue-agent", "original", WorkItemState::Open);
    let second = WorkItemRecord::new("queue-agent", "second", WorkItemState::Open);
    host.runtime_db().work_items().insert_new(&item).unwrap();
    host.runtime_db().work_items().insert_new(&second).unwrap();
    let mut agent = AgentState::new("queue-agent");
    agent.current_work_item_id = Some(item.id.clone());
    host.runtime_db()
        .agent_states()
        .upsert_for_fixture(&agent)
        .unwrap();
    let storage = host.operator_agent_read_storage("queue-agent").unwrap();
    let legacy = storage.work_queue_read_model().unwrap();
    let events_before = storage.read_recent_events(100).unwrap();
    let state = AppState::for_tcp(host.clone());
    let list = "/api/agents/queue-agent/work-items";
    let detail = format!("{list}/{}", item.id);
    assert!(host.try_get_loaded_runtime("queue-agent").await.is_none());

    for path in [list, detail.as_str()] {
        for expected in [None, Some("1")] {
            let (status, headers, body) = request(&state, path, expected).await;
            assert_eq!(status, StatusCode::OK, "{path}");
            assert_eq!(headers["x-holon-agent-id"], "queue-agent");
            assert_eq!(headers["x-holon-agent-incarnation"], "1");
            let expected_body = if path == list {
                serde_json::to_value(&legacy.items).unwrap()
            } else {
                serde_json::to_value(
                    legacy
                        .items
                        .iter()
                        .find(|entry| entry.id == item.id)
                        .unwrap(),
                )
                .unwrap()
            };
            assert_eq!(body, expected_body, "legacy projection must not change");
        }
        for expected in ["2", "invalid", "0", "", "-1", "18446744073709551616"] {
            let (status, headers, body) = request(&state, path, Some(expected)).await;
            assert_eq!(status, StatusCode::CONFLICT, "{path}: {expected}");
            assert_eq!(body["code"], "conversation_identity_changed");
            assert_eq!(body["retryable"], false);
            assert!(!headers.contains_key("x-holon-agent-incarnation"));
        }
    }
    let (_, _, limited) = request(&state, &format!("{list}?limit=1"), Some("1")).await;
    assert_eq!(limited.as_array().unwrap().len(), 1);
    let missing = format!("{list}/missing");
    assert_eq!(
        request(&state, &missing, Some("1")).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        request(&state, &missing, Some("2")).await.0,
        StatusCode::CONFLICT
    );
    let mut authenticated = state.clone();
    authenticated.require_control_token = true;
    assert_eq!(
        request(&authenticated, list, Some("invalid")).await.0,
        StatusCode::UNAUTHORIZED,
        "authentication must precede incarnation validation"
    );
    assert_eq!(
        storage.read_recent_events(100).unwrap(),
        events_before,
        "GET must not append business events"
    );
    assert_eq!(storage.read_agent().unwrap(), Some(agent));
    assert_eq!(
        host.runtime_db().work_items().latest(&item.id).unwrap(),
        Some(item.clone())
    );
    assert!(host.try_get_loaded_runtime("queue-agent").await.is_none());

    host.runtime_db()
        .transaction(|tx| {
            tx.execute(
                "UPDATE agent_identities SET payload_json = json_set(payload_json, '$.incarnation', 2)
                 WHERE agent_id = 'queue-agent'",
                [],
            )?;
            tx.execute(
                "UPDATE work_items SET objective = 'replacement-only',
                 payload_json = json_set(payload_json, '$.objective', 'replacement-only')
                 WHERE agent_id = 'queue-agent'",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    for path in [list, detail.as_str()] {
        let (status, _, body) = request(&state, path, Some("1")).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(body["code"], "conversation_identity_changed");
        assert!(!body.to_string().contains("replacement-only"));
        for expected in [None, Some("2")] {
            let (status, headers, body) = request(&state, path, expected).await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(headers["x-holon-agent-incarnation"], "2");
            assert!(body.to_string().contains("replacement-only"));
        }
    }
    assert!(host.try_get_loaded_runtime("queue-agent").await.is_none());
}

#[tokio::test]
async fn task_detail_http_incarnation_binding_fences_status_output_and_tool_execution() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(
        home.path().join("config.json"),
        r#"{"model":{"default":"openai/gpt-5.4"}}"#,
    )
    .unwrap();
    let config = holon_runtime::test_env::load_fixture_config(home.path()).unwrap();
    let host = RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("done"))).unwrap();
    host.create_named_agent("detail-agent", None).await.unwrap();
    host.unload_runtime("detail-agent").await;
    let now = chrono::Utc::now();
    let task = TaskRecord {
        id: "task-detail-1".into(),
        agent_id: "detail-agent".into(),
        kind: TaskKind::CommandTask,
        status: TaskStatus::Completed,
        created_at: now,
        updated_at: now,
        parent_message_id: None,
        work_item_id: None,
        summary: Some("terminal detail".into()),
        detail: None,
        recovery: None,
    };
    host.runtime_db().tasks().upsert(&task).unwrap();
    host.runtime_db()
        .evidence()
        .append_tool_execution(&ToolExecutionRecord {
            id: "tool-detail-1".into(),
            agent_id: "detail-agent".into(),
            work_item_id: None,
            turn_index: 1,
            turn_id: None,
            tool_name: "ExecCommand".into(),
            created_at: now,
            completed_at: None,
            duration_ms: 0,
            authority_class: AuthorityClass::RuntimeInstruction,
            status: ToolExecutionStatus::Success,
            input: serde_json::json!({"cmd": "echo ok"}),
            output: serde_json::json!({"exit_status": 0}),
            summary: "detail read".into(),
            call_binding: None,
            invocation_surface: None,
        })
        .unwrap();
    assert!(host.try_get_loaded_runtime("detail-agent").await.is_none());
    let state = AppState::for_tcp(host.clone());
    let status_path = "/api/agents/detail-agent/tasks/task-detail-1";
    let output_path = "/api/agents/detail-agent/tasks/task-detail-1/output";
    let tool_path = "/api/agents/detail-agent/tool-executions/tool-detail-1";

    for expected in [None, Some("1")] {
        let (status, headers, body) = request(&state, status_path, expected).await;
        assert_eq!(status, StatusCode::OK, "status: {expected:?}");
        assert_eq!(headers["x-holon-agent-id"], "detail-agent");
        assert_eq!(headers["x-holon-agent-incarnation"], "1");
        assert_eq!(body["task_id"], "task-detail-1");
        assert_eq!(body["summary"], "terminal detail");

        let (status, headers, body) = request(&state, tool_path, expected).await;
        assert_eq!(status, StatusCode::OK, "tool: {expected:?}");
        assert_eq!(headers["x-holon-agent-id"], "detail-agent");
        assert_eq!(headers["x-holon-agent-incarnation"], "1");
        assert_eq!(body["id"], "tool-detail-1");
        assert_eq!(body["agent_id"], "detail-agent");

        // The runtime stays unloaded, so an identity-admitted output read
        // must still refuse the payload with task_not_live.
        let (status, _, body) = request(&state, output_path, expected).await;
        assert_eq!(status, StatusCode::CONFLICT, "output: {expected:?}");
        assert_eq!(body["code"], "task_not_live");
    }
    for expected in ["2", "invalid", "0"] {
        for path in [status_path, output_path, tool_path] {
            let (status, headers, body) = request(&state, path, Some(expected)).await;
            assert_eq!(status, StatusCode::CONFLICT, "{path}: {expected}");
            assert_eq!(body["code"], "conversation_identity_changed");
            assert!(!headers.contains_key("x-holon-agent-incarnation"));
        }
    }
    let missing_status = "/api/agents/detail-agent/tasks/missing";
    let missing_tool = "/api/agents/detail-agent/tool-executions/missing";
    assert_eq!(
        request(&state, missing_status, Some("1")).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        request(&state, missing_status, Some("2")).await.0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        request(&state, missing_tool, Some("1")).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        request(&state, missing_tool, Some("2")).await.0,
        StatusCode::CONFLICT
    );

    host.runtime_db()
        .transaction(|tx| {
            tx.execute(
                "UPDATE agent_identities SET payload_json = json_set(payload_json, '$.incarnation', 2)
                 WHERE agent_id = 'detail-agent'",
                [],
            )?;
            tx.execute(
                "UPDATE tasks SET payload_json = json_set(payload_json, '$.summary', 'replacement-only')
                 WHERE task_id = 'task-detail-1'",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    for path in [status_path, output_path, tool_path] {
        let (status, _, body) = request(&state, path, Some("1")).await;
        assert_eq!(status, StatusCode::CONFLICT, "{path}");
        assert_eq!(body["code"], "conversation_identity_changed");
        assert!(!body.to_string().contains("replacement-only"));
    }
    let (status, headers, body) = request(&state, status_path, Some("2")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["x-holon-agent-incarnation"], "2");
    assert_eq!(body["summary"], "replacement-only");
    let (status, headers, _) = request(&state, tool_path, Some("2")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["x-holon-agent-incarnation"], "2");
    assert!(host.try_get_loaded_runtime("detail-agent").await.is_none());
}

#[tokio::test]
async fn work_items_result_format_preserves_contracts_and_scopes_completion_evidence_reads() {
    if crate::diagnostics::io_probe::run_isolated_test(
        module_path!(),
        "work_items_result_format_preserves_contracts_and_scopes_completion_evidence_reads",
    ) {
        return;
    }
    use crate::runtime_db::cold_fixture::{ColdFixtureEvidence, ColdFixtureWriter};
    use crate::types::{
        AgentStatus, AuthorityClass, BriefContentSource, BriefContentSourceRelation, BriefKind,
        BriefRecord, ControlAction, DeliverySummaryRecord, MessageBody, MessageEnvelope,
        MessageKind, MessageOrigin, Priority, TranscriptEntry, TranscriptEntryKind,
        WorkItemPlanStatus,
    };

    let home = tempfile::tempdir().unwrap();
    std::fs::write(
        home.path().join("config.json"),
        r#"{"model":{"default":"openai/gpt-5.4"}}"#,
    )
    .unwrap();
    let config = holon_runtime::test_env::load_fixture_config(home.path()).unwrap();
    let setup_host =
        RuntimeHost::new_with_provider(config.clone(), Arc::new(StubProvider::new("done")))
            .unwrap();
    setup_host
        .create_named_agent("result-agent", None)
        .await
        .unwrap();
    let setup_rt = setup_host
        .get_or_create_agent("result-agent")
        .await
        .unwrap();
    setup_rt.control(ControlAction::Stop).await.unwrap();
    let db = setup_host.runtime_db().clone();
    drop(setup_rt);
    setup_host.shutdown().await.unwrap();
    drop(setup_host);

    let base: chrono::DateTime<chrono::Utc> = "2026-06-15T12:00:00Z".parse().unwrap();
    let writer = ColdFixtureWriter::new(&db, "result-agent").unwrap();
    let storage =
        crate::storage::AppStorage::new_for_agent(home.path(), "result-agent", db.clone()).unwrap();

    // Seed 135 completed items (> 128 ordinary terminal window), exercising:
    // - AssistantRound transcript-backed Brief (rank 0)
    // - IncomingMessage transcript+message-backed Brief (rank 3)
    // - Missing/pruned transcript fallback Brief (rank 4)
    // - Inline Briefs (ranks 5..30)
    // - WorkItem.result_summary matched against DeliverySummary (rank 1)
    // - Legacy item with 150 older summaries (including an older malformed
    //   payload), same-timestamp tie-break, and newest empty summary fallback (rank 2)
    // - Unselected historical delivery summaries outside the requested limit (ranks 30..135)
    for rank in (0..135usize).rev() {
        let ts = base - chrono::Duration::seconds(rank as i64 + 10);
        let id = format!("work-res-{rank:04}");
        let mut item = WorkItemRecord::new(
            "result-agent",
            format!("completed objective {rank:04}"),
            WorkItemState::Completed,
        );
        item.id = id.clone();
        item.plan_status = WorkItemPlanStatus::Ready;
        item.created_at = ts;
        item.updated_at = ts;

        if rank == 0 {
            let mut transcript = TranscriptEntry::new(
                "result-agent",
                TranscriptEntryKind::AssistantRound,
                Some(100),
                None,
                serde_json::json!({
                    "blocks": [{"type": "text", "text": "resolved transcript report 0000"}]
                }),
            );
            transcript.id = "transcript-res-0000".into();
            transcript.created_at = ts;

            let mut brief = BriefRecord::new(
                "result-agent",
                BriefKind::Result,
                "brief preview 0000",
                None,
                None,
            );
            brief.id = "brief-res-0000".into();
            brief.work_item_id = Some(id.clone());
            brief.turn_index = Some(100);
            brief.created_at = ts;
            brief.content_source = BriefContentSource::TranscriptEntry {
                entry_id: transcript.id.clone(),
                relation: BriefContentSourceRelation::Finalizes,
            };
            item.result_brief_id = Some(brief.id.clone());
            item.result_summary = Some("fallback summary 0000".into());
            writer.insert_work(&item).unwrap();
            writer
                .insert(ColdFixtureEvidence::Transcript(&transcript))
                .unwrap();
            writer.insert(ColdFixtureEvidence::Brief(&brief)).unwrap();
        } else if rank == 3 {
            let mut msg = MessageEnvelope::new(
                "result-agent",
                MessageKind::OperatorPrompt,
                MessageOrigin::Operator {
                    actor_id: None,
                    actor_display_name: None,
                },
                AuthorityClass::OperatorInstruction,
                Priority::Normal,
                MessageBody::Text {
                    text: "resolved incoming message report 0003".into(),
                },
            );
            msg.id = "msg-res-0003".into();
            msg.message_seq = Some(1);
            msg.created_at = ts;

            let mut transcript = TranscriptEntry::new(
                "result-agent",
                TranscriptEntryKind::IncomingMessage,
                Some(103),
                Some(msg.id.clone()),
                serde_json::json!({"text": "stale transcript projection"}),
            );
            transcript.id = "transcript-res-0003".into();
            transcript.created_at = ts;

            let mut brief = BriefRecord::new(
                "result-agent",
                BriefKind::Result,
                "brief preview 0003",
                None,
                None,
            );
            brief.id = "brief-res-0003".into();
            brief.work_item_id = Some(id.clone());
            brief.turn_index = Some(103);
            brief.created_at = ts;
            brief.content_source = BriefContentSource::TranscriptEntry {
                entry_id: transcript.id.clone(),
                relation: BriefContentSourceRelation::DerivedFrom,
            };
            item.result_brief_id = Some(brief.id.clone());
            writer.insert_work(&item).unwrap();
            writer.insert(ColdFixtureEvidence::Message(&msg)).unwrap();
            writer
                .insert(ColdFixtureEvidence::Transcript(&transcript))
                .unwrap();
            writer.insert(ColdFixtureEvidence::Brief(&brief)).unwrap();
        } else if rank == 4 {
            let mut transcript = TranscriptEntry::new(
                "result-agent",
                TranscriptEntryKind::AssistantRound,
                Some(104),
                None,
                serde_json::json!({"blocks": []}),
            );
            transcript.id = "transcript-empty-0004".into();
            transcript.created_at = ts;

            let mut brief = BriefRecord::new(
                "result-agent",
                BriefKind::Result,
                "brief fallback 0004",
                None,
                None,
            );
            brief.id = "brief-res-0004".into();
            brief.work_item_id = Some(id.clone());
            brief.turn_index = Some(104);
            brief.created_at = ts;
            brief.content_source = BriefContentSource::TranscriptEntry {
                entry_id: transcript.id.clone(),
                relation: BriefContentSourceRelation::Finalizes,
            };
            item.result_brief_id = Some(brief.id.clone());
            writer.insert_work(&item).unwrap();
            writer
                .insert(ColdFixtureEvidence::Transcript(&transcript))
                .unwrap();
            writer.insert(ColdFixtureEvidence::Brief(&brief)).unwrap();
        } else if (5..30).contains(&rank) {
            let mut brief = BriefRecord::new(
                "result-agent",
                BriefKind::Result,
                format!("brief report {rank:04}"),
                None,
                None,
            );
            brief.id = format!("brief-res-{rank:04}");
            brief.work_item_id = Some(id.clone());
            brief.turn_index = Some(100 + rank as u64);
            brief.created_at = ts;
            item.result_brief_id = Some(brief.id.clone());
            item.result_summary = Some(format!("fallback summary {rank:04}"));
            writer.insert_work(&item).unwrap();
            writer.insert(ColdFixtureEvidence::Brief(&brief)).unwrap();
        } else if rank == 1 {
            item.result_summary = Some("work-item-inline-summary".into());
            writer.insert_work(&item).unwrap();
            let mut matching = DeliverySummaryRecord::new(
                "result-agent",
                &id,
                "work-item-inline-summary",
                Some(77),
                None,
            );
            matching.id = "delivery-inline-match".into();
            matching.created_at = ts;
            storage.append_delivery_summary(&matching).unwrap();
        } else if rank == 2 {
            writer.insert_work(&item).unwrap();
            for hist_idx in 0..150usize {
                let mut old = DeliverySummaryRecord::new(
                    "result-agent",
                    &id,
                    format!("legacy summary {hist_idx:04}"),
                    Some(10),
                    None,
                );
                old.id = format!("delivery-old-{hist_idx:04}");
                old.created_at = ts - chrono::Duration::seconds((200 - hist_idx) as i64);
                storage.append_delivery_summary(&old).unwrap();
            }
            for (del_id, text, offset) in [
                ("delivery-tie-a", "older tie loser", 0),
                ("delivery-tie-z", "canonical tie winner", 0),
                ("delivery-newest-empty", "", 5),
            ] {
                let mut summary =
                    DeliverySummaryRecord::new("result-agent", &id, text, Some(88), None);
                summary.id = del_id.into();
                summary.created_at = ts + chrono::Duration::seconds(offset);
                storage.append_delivery_summary(&summary).unwrap();
            }
        } else {
            writer.insert_work(&item).unwrap();
            let mut summary = DeliverySummaryRecord::new(
                "result-agent",
                &id,
                format!("historical delivery {rank:04}"),
                Some(1),
                None,
            );
            summary.id = format!("delivery-hist-{rank:04}");
            summary.created_at = ts;
            storage.append_delivery_summary(&summary).unwrap();
        }
    }

    let mut current = WorkItemRecord::new("result-agent", "current open", WorkItemState::Open);
    current.id = "work-res-open-current".into();
    current.plan_status = WorkItemPlanStatus::NeedsInput;
    current.created_at = base;
    current.updated_at = base;
    writer.insert_work(&current).unwrap();

    let mut agent_state = storage.read_agent().unwrap().unwrap();
    agent_state.status = AgentStatus::Stopped;
    agent_state.current_run_id = None;
    agent_state.current_work_item_id = Some(current.id.clone());
    writer.finish_state(&agent_state).unwrap();

    // Corrupt an unselected historical delivery summary row (rank 120), an
    // unused delivery summary row on rank 0 (which resolves via its Brief),
    // AND an older summary (`delivery-old-0050`) behind `delivery-tie-z` on
    // selected item `work-res-0002` to prove older bodies on selected items
    // are never decoded once a newer non-empty summary wins.
    let mut extra_for_brief_item =
        DeliverySummaryRecord::new("result-agent", "work-res-0000", "unused", Some(1), None);
    extra_for_brief_item.id = "delivery-unused-on-brief-item".into();
    extra_for_brief_item.created_at = base;
    storage
        .append_delivery_summary(&extra_for_brief_item)
        .unwrap();
    db.transaction(|tx| {
        tx.execute(
            "UPDATE delivery_summaries SET payload_json = '{unselected-malformed'
             WHERE evidence_id IN (
               'delivery-hist-0120',
               'delivery-unused-on-brief-item',
               'delivery-old-0050'
             )",
            [],
        )?;
        Ok(())
    })
    .unwrap();
    drop(storage);
    drop(writer);
    drop(db);

    let mut probe = crate::diagnostics::io_probe::IoProbe::start();
    let host = RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("done"))).unwrap();
    host.control_public_agent("result-agent", ControlAction::Start)
        .await
        .unwrap();
    let rt = host.get_or_create_agent("result-agent").await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while rt.storage().read_agent().unwrap().unwrap().status != AgentStatus::Asleep {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();

    let mut state = AppState::for_tcp(host.clone());
    state.require_control_token = false;

    // 1. Auth precedence must reject unauthenticated format=result requests first.
    let mut authenticated = state.clone();
    authenticated.require_control_token = true;
    assert_eq!(
        request(
            &authenticated,
            "/api/agents/result-agent/work-items?format=result&filter=bogus",
            None,
        )
        .await
        .0,
        StatusCode::UNAUTHORIZED
    );

    // 2. Limit clamping (0 -> 1, 500 -> 100), `total_matching` (1 open + 128 window = 129),
    // and completion report source semantics without scanning unselected malformed rows.
    let (status, _, clamped_low) = request(
        &state,
        "/api/agents/result-agent/work-items?format=result&limit=0",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{clamped_low}");
    assert_eq!(clamped_low["limit"], 1);
    assert_eq!(clamped_low["returned"], 1);
    assert_eq!(clamped_low["total_matching"], 129);
    assert_eq!(clamped_low["context"]["current_work_item_id"], current.id);

    let (status, _, clamped_high) = request(
        &state,
        "/api/agents/result-agent/work-items?format=result&limit=500",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{clamped_high}");
    assert_eq!(clamped_high["limit"], 100);
    assert_eq!(clamped_high["returned"], 100);
    assert_eq!(clamped_high["total_matching"], 129);

    let (status, _, top6) = request(
        &state,
        "/api/agents/result-agent/work-items?format=result&limit=6",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{top6}");
    let items = top6["work_items"].as_array().unwrap();
    assert_eq!(items.len(), 6);
    assert_eq!(items[0]["id"], "work-res-open-current");
    assert!(items[0]["completion_report"].is_null());
    assert_eq!(items[1]["id"], "work-res-0000");
    assert_eq!(items[1]["completion_report"]["source"], "result_brief");
    assert_eq!(items[1]["completion_report"]["brief_id"], "brief-res-0000");
    assert_eq!(
        items[1]["completion_report"]["text"],
        "resolved transcript report 0000"
    );
    assert_eq!(items[2]["id"], "work-res-0001");
    assert_eq!(
        items[2]["completion_report"]["source"],
        "work_item_result_summary"
    );
    assert_eq!(
        items[2]["completion_report"]["text"],
        "work-item-inline-summary"
    );
    assert_eq!(items[2]["completion_report"]["source_turn_index"], 77);
    assert_eq!(
        items[2]["completion_report"]["delivery_summary_id"],
        "delivery-inline-match"
    );
    assert_eq!(items[3]["id"], "work-res-0002");
    assert_eq!(items[3]["completion_report"]["source"], "delivery_summary");
    assert_eq!(
        items[3]["completion_report"]["text"],
        "canonical tie winner"
    );
    assert_eq!(
        items[3]["completion_report"]["delivery_summary_id"],
        "delivery-tie-z"
    );
    assert_eq!(items[4]["id"], "work-res-0003");
    assert_eq!(items[4]["completion_report"]["source"], "result_brief");
    assert_eq!(
        items[4]["completion_report"]["text"],
        "resolved incoming message report 0003"
    );
    assert_eq!(items[5]["id"], "work-res-0004");
    assert_eq!(items[5]["completion_report"]["source"], "result_brief");
    assert_eq!(items[5]["completion_report"]["text"], "brief fallback 0004");

    // 3. Non-HTTP tool calls must not activate or mutate HTTP route trace state.
    let (direct_value, non_http_trace) =
        crate::diagnostics::io_probe::with_work_items_request_trace(
            crate::tool::list_work_items_json(&rt, Some("completed"), 5),
        )
        .await;
    assert_eq!(direct_value.unwrap()["returned"], 5);
    assert_eq!(non_http_trace.handler_total_ns, 0);
    assert_eq!(non_http_trace.snapshot_capture_ns, 0);
    assert_eq!(non_http_trace.db_brief_rows_read, 0);

    // 4. Default array stage nesting: post-await truncation stays at handler level.
    let ((arr_status, _, arr_body), array_trace) =
        crate::diagnostics::io_probe::with_work_items_request_trace(request(
            &state,
            "/api/agents/result-agent/work-items?limit=4",
            None,
        ))
        .await;
    assert_eq!(arr_status, StatusCode::OK, "{arr_body}");
    assert!(
        array_trace.read_block_await_ns
            >= array_trace
                .blocking_pool_queue_ns
                .saturating_add(array_trace.reader_checkout_wait_ns)
                .saturating_add(array_trace.db_read_ns)
                .saturating_add(array_trace.project_assemble_ns),
        "read_block_await_ns must strictly enclose its blocking children: {array_trace:?}"
    );
    assert!(
        array_trace.handler_total_ns
            >= array_trace
                .host_preflight_ns
                .saturating_add(array_trace.read_block_await_ns)
                .saturating_add(array_trace.array_truncate_ns)
                .saturating_add(array_trace.json_encode_ns),
        "handler_total_ns must enclose handler-level stages including array_truncate_ns: {array_trace:?}"
    );

    // 5. Batched brief/transcript/message lookup & two-phase delivery summary regression:
    // reading 25 completed items must batch briefs + transcripts + messages, skip
    // delivery_summaries for brief-resolved items, and decode only 3 summary bodies
    // (1 on rank 1 + newest empty & winner on rank 2, skipping 151 older summaries).
    probe.reset();
    let ((status, _, completed25), trace) =
        crate::diagnostics::io_probe::with_work_items_request_trace(request(
            &state,
            "/api/agents/result-agent/work-items?format=result&filter=completed&limit=25",
            None,
        ))
        .await;
    let counters = probe.snapshot().counters;
    assert_eq!(status, StatusCode::OK, "{completed25}");
    assert_eq!(completed25["returned"], 25);
    assert_eq!(completed25["total_matching"], 128);
    assert_eq!(trace.db_brief_rows_read, 23);
    assert_eq!(trace.db_transcript_rows_read, 3);
    assert_eq!(trace.db_message_rows_read, 1);
    assert_eq!(trace.db_delivery_summary_headers_scanned, 154);
    assert_eq!(trace.db_delivery_summary_rows_read, 3);
    assert!(
        trace.snapshot_capture_ns
            >= trace
                .mutation_owner_wait_ns
                .saturating_add(trace.snapshot_read_prepare_ns),
        "snapshot_capture_ns must enclose owner reservation wait + preparation: {trace:?}"
    );
    assert!(
        counters.sql_read_statements <= 14,
        "expected batched SQL reads (not N+1 per item or per historical summary), got {}",
        counters.sql_read_statements
    );

    drop(rt);
    host.shutdown().await.unwrap();
}
