use super::*;
use serde_json::json;

#[test]
fn trimmed_capabilities_omit_fs_and_terminal() {
    let value = serde_json::to_value(ClientCapabilities::trimmed()).unwrap();
    assert_eq!(value, json!({}));
    let capabilities = ClientCapabilities::trimmed();
    assert!(!capabilities.advertises_fs());
    assert!(!capabilities.advertises_terminal());
}

#[test]
fn explicit_capabilities_are_serialized() {
    let mut capabilities = ClientCapabilities::trimmed().with_terminal();
    capabilities.fs = Some(FsCapabilities {
        read_text_file: true,
        write_text_file: false,
    });
    let value = serde_json::to_value(capabilities).unwrap();
    assert_eq!(
        value,
        json!({
            "terminal": true,
            "fs": {"readTextFile": true, "writeTextFile": false},
        })
    );
}

#[test]
fn optional_observation_capabilities_use_wire_object_markers() {
    let capabilities = ClientCapabilities::trimmed()
        .with_plan_observation()
        .with_subagent_observation()
        .with_elicitation_form();
    assert!(capabilities.advertises_subagents());
    assert!(capabilities.advertises_elicitation_form());
    assert_eq!(
        serde_json::to_value(capabilities).unwrap(),
        json!({
            "plan": true,
            "subagents": {},
            "elicitation": {"form": {}},
        })
    );
}

#[test]
fn parses_subagent_update_without_granting_supervision() {
    let notification = SessionNotification::from_params(Some(&json!({
        "sessionId": "parent",
        "update": {
            "sessionUpdate": "subagent_update",
            "sessionId": "child-1",
            "title": "Research",
            "description": "Read-only child",
            "state": {"status": "working"},
        },
    })))
    .unwrap()
    .expect("subagent notification");
    let SessionUpdate::SubagentUpdate {
        session_id,
        title,
        state,
        ..
    } = notification.update
    else {
        panic!("expected subagent update");
    };
    assert_eq!(session_id, "child-1");
    assert_eq!(title.as_deref(), Some("Research"));
    assert_eq!(state, Some(json!({"status": "working"})));
}

#[test]
fn initialize_result_reads_session_capabilities_from_agent_capabilities() {
    let result: InitializeResult = serde_json::from_value(json!({
        "protocolVersion": 1,
        "agentCapabilities": {
            "loadSession": true,
            "sessionCapabilities": {"resume": {}, "list": {}},
        },
        "authMethods": [{"id": "oauth-personal", "name": "Personal OAuth"}],
    }))
    .unwrap();
    assert!(result.supports_resume());
    assert!(result.supports_load());
    assert!(result
        .agent_capabilities
        .session_capabilities
        .supports_list());
    assert_eq!(result.auth_methods[0].id, "oauth-personal");
}

#[test]
fn absent_or_null_session_capabilities_mean_unsupported() {
    let result: InitializeResult = serde_json::from_value(json!({
        "protocolVersion": 1,
        "agentCapabilities": {
            "loadSession": false,
            "sessionCapabilities": {"resume": null},
        },
    }))
    .unwrap();
    assert!(!result.supports_resume());
    assert!(!result.supports_load());
}

#[test]
fn legacy_top_level_session_capabilities_never_grant_support() {
    // A top-level block is not part of ACP wire v1: tolerate it, but never
    // read resume/load support from it.
    let result: InitializeResult = serde_json::from_value(json!({
        "protocolVersion": 1,
        "agentCapabilities": {"loadSession": false},
        "sessionCapabilities": {"resume": true, "load": true},
    }))
    .unwrap();
    assert!(!result.supports_resume());
    assert!(!result.supports_load());
    assert_eq!(result.extra["sessionCapabilities"]["resume"], json!(true));
}

#[test]
fn projects_known_and_unknown_session_updates() {
    let params = json!({
        "sessionId": "s1",
        "update": {"sessionUpdate": "agent_thought_chunk", "content": {"type": "text", "text": "thinking"}},
    });
    let notification = SessionNotification::from_params(Some(&params))
        .unwrap()
        .unwrap();
    assert_eq!(notification.session_id, "s1");
    assert!(matches!(
        notification.update,
        SessionUpdate::AgentThoughtChunk { .. }
    ));

    let params = json!({
        "sessionId": "s1",
        "update": {"sessionUpdate": "future_variant", "payload": {"x": 1}},
    });
    let notification = SessionNotification::from_params(Some(&params))
        .unwrap()
        .unwrap();
    assert_eq!(notification.update, SessionUpdate::Unknown);
    assert_eq!(notification.raw["payload"], json!({"x": 1}));
}

#[test]
fn maps_flat_tool_updates_without_rewriting_raw_evidence() {
    let start = json!({
        "sessionUpdate": "tool_call", "toolCallId": "t1", "kind": "execute",
        "status": "in_progress", "rawInput": {"secret": "input"}
    });
    let end = json!({
        "sessionUpdate": "tool_call_update", "toolCallId": "t1",
        "status": "completed", "rawOutput": {"secret": "output"}
    });
    let parse = |raw: &Value| {
        let params = json!({"sessionId": "s1", "update": raw});
        let notification = SessionNotification::from_params(Some(&params))
            .unwrap()
            .unwrap();
        assert_eq!(&notification.raw, raw);
        notification.update
    };
    assert!(
        matches!(parse(&start), SessionUpdate::ToolCall { tool_call }
        if tool_call.tool_call_id == "t1" && tool_call.kind.as_deref() == Some("execute")
            && tool_call.status == Some(ToolCallStatus::InProgress)
            && tool_call.raw_input == Some(json!({"secret": "input"})))
    );
    assert!(
        matches!(parse(&end), SessionUpdate::ToolCallUpdate { tool_call_update }
        if tool_call_update.tool_call_id == "t1"
            && tool_call_update.status == Some(ToolCallStatus::Completed)
            && tool_call_update.raw_output == Some(json!({"secret": "output"})))
    );
}

#[test]
fn maps_tool_call_and_usage_updates() {
    let params = json!({
        "sessionId": "s1",
        "update": {"sessionUpdate": "tool_call", "toolCall": {"toolCallId": "t1", "status": "in_progress"}},
    });
    let notification = SessionNotification::from_params(Some(&params))
        .unwrap()
        .unwrap();
    match notification.update {
        SessionUpdate::ToolCall { tool_call } => {
            assert_eq!(tool_call.tool_call_id, "t1");
            assert_eq!(tool_call.status, Some(ToolCallStatus::InProgress));
        }
        other => panic!("unexpected update: {other:?}"),
    }

    let params = json!({
        "sessionId": "s1",
        "update": {"sessionUpdate": "usage_update", "used": 10, "size": 100},
    });
    let notification = SessionNotification::from_params(Some(&params))
        .unwrap()
        .unwrap();
    assert_eq!(
        notification.update,
        SessionUpdate::UsageUpdate {
            used: 10,
            size: 100,
            cost: None,
        }
    );

    let params = json!({
        "sessionId": "s1",
        "update": {
            "sessionUpdate": "usage_update",
            "used": 10,
            "size": 100,
            "cost": {"amount": 0.25, "currency": "USD"},
        },
    });
    let notification = SessionNotification::from_params(Some(&params))
        .unwrap()
        .unwrap();
    assert_eq!(
        notification.update,
        SessionUpdate::UsageUpdate {
            used: 10,
            size: 100,
            cost: Some(UsageCost {
                amount: 0.25,
                currency: "USD".to_string(),
            }),
        }
    );
}

#[test]
fn parses_prompt_result_stop_reason() {
    let result: PromptResult = serde_json::from_value(json!({"stopReason": "cancelled"})).unwrap();
    assert_eq!(result.stop_reason, StopReason::Cancelled);
    let unknown: PromptResult = serde_json::from_value(json!({"stopReason": "future"})).unwrap();
    assert_eq!(unknown.stop_reason, StopReason::Unknown);
}

#[test]
fn system_prompt_capability_requires_explicit_append_semantics() {
    let caps_with = |val: Option<Value>| SessionCapabilities {
        system_prompt: val,
        ..Default::default()
    };
    assert!(!caps_with(None).supports_system_prompt_append());
    assert!(!caps_with(Some(Value::Null)).supports_system_prompt_append());
    assert!(!caps_with(Some(json!(false))).supports_system_prompt_append());
    assert!(!caps_with(Some(json!(true))).supports_system_prompt_append());
    assert!(!caps_with(Some(json!({}))).supports_system_prompt_append());
    assert!(!caps_with(Some(json!({"append": false}))).supports_system_prompt_append());
    assert!(!caps_with(Some(json!({"mode": "replace"}))).supports_system_prompt_append());
    assert!(!caps_with(Some(json!({"append": false, "mode": "append"})))
        .supports_system_prompt_append());
    assert!(caps_with(Some(json!({"append": true}))).supports_system_prompt_append());
    assert!(caps_with(Some(json!({"mode": "append"}))).supports_system_prompt_append());
}

#[test]
fn parses_thought_level_config_option_and_tracks_dynamic_updates() {
    let mut session: SessionInfo = serde_json::from_value(json!({
        "sessionId": "s1",
        "configOptions": [
            {
                "id": "model",
                "name": "Model",
                "category": "model",
                "type": "select",
                "currentValue": "gemini-4-neon",
                "options": [
                    {"value": "gemini-4-neon", "name": "Gemini 4 Neon"},
                    {"value": "claude-opus-5-5", "name": "Claude Opus 5.5"},
                    {"value": "gemini-pro-orchestrator", "name": "Orchestrator"}
                ]
            },
            {
                "id": "thought_level",
                "name": "Thinking Level",
                "category": "thought_level",
                "type": "select",
                "currentValue": "high",
                "options": [
                    {"value": "low", "name": "Low"},
                    {"value": "medium", "name": "Medium"},
                    {"value": "high", "name": "High"},
                    {"value": "xhigh", "name": "Extra"}
                ]
            }
        ]
    }))
    .unwrap();

    assert!(session.has_thinking_level_advertisement());
    assert_eq!(session.thought_level_config_id(), Some("thought_level"));
    assert_eq!(session.current_thinking_level(), Some("high"));
    assert_eq!(
        session.thinking_level_choices(),
        vec![
            SessionThinkingChoice {
                value: "low".into(),
                name: "Low".into(),
            },
            SessionThinkingChoice {
                value: "medium".into(),
                name: "Medium".into(),
            },
            SessionThinkingChoice {
                value: "high".into(),
                name: "High".into(),
            },
            SessionThinkingChoice {
                value: "xhigh".into(),
                name: "Extra".into(),
            },
        ]
    );

    // ConfigOptionUpdate shrinks 4 tiers -> 3 tiers (e.g. switching to claude-opus-5-5).
    let update_3 = SessionNotification::from_params(Some(&json!({
        "sessionId": "s1",
        "update": {
            "sessionUpdate": "config_option_update",
            "configOptions": [
                {
                    "id": "model",
                    "category": "model",
                    "type": "select",
                    "currentValue": "claude-opus-5-5",
                    "options": [{"value": "claude-opus-5-5", "name": "Claude Opus 5.5"}]
                },
                {
                    "id": "thought_level",
                    "category": "thought_level",
                    "type": "select",
                    "currentValue": "medium",
                    "options": [
                        {"value": "low", "name": "Low"},
                        {"value": "medium", "name": "Medium"},
                        {"value": "high", "name": "High"}
                    ]
                }
            ]
        }
    })))
    .unwrap()
    .unwrap();
    let SessionUpdate::ConfigOptionUpdate { config_options } = update_3.update else {
        panic!("expected ConfigOptionUpdate");
    };
    session.apply_config_options(config_options);
    assert!(session.has_thinking_level_advertisement());
    assert_eq!(session.current_model_id(), Some("claude-opus-5-5"));
    assert_eq!(session.current_thinking_level(), Some("medium"));
    assert_eq!(session.thinking_level_choices().len(), 3);
    assert!(!session
        .thinking_level_choices()
        .iter()
        .any(|c| c.value == "xhigh"));

    // ConfigOptionUpdate removes thought_level (e.g. switching to Orchestrator).
    let update_none = SessionNotification::from_params(Some(&json!({
        "sessionId": "s1",
        "update": {
            "sessionUpdate": "config_option_update",
            "configOptions": [
                {
                    "id": "model",
                    "category": "model",
                    "type": "select",
                    "currentValue": "gemini-pro-orchestrator",
                    "options": [{"value": "gemini-pro-orchestrator", "name": "Orchestrator"}]
                }
            ]
        }
    })))
    .unwrap()
    .unwrap();
    let SessionUpdate::ConfigOptionUpdate { config_options } = update_none.update else {
        panic!("expected ConfigOptionUpdate");
    };
    session.apply_config_options(config_options);
    assert!(session.has_thinking_level_advertisement());
    assert_eq!(session.thought_level_config_id(), None);
    assert_eq!(session.current_thinking_level(), None);
    assert!(session.thinking_level_choices().is_empty());
}

#[test]
fn legacy_session_without_config_options_reports_no_thinking_advertisement() {
    let session: SessionInfo = serde_json::from_value(json!({
        "sessionId": "legacy-1",
        "models": {
            "currentModelId": "legacy-model",
            "availableModels": [{"modelId": "legacy-model", "name": "Legacy"}]
        }
    }))
    .unwrap();
    assert!(session.has_model_advertisement());
    assert!(!session.has_thinking_level_advertisement());
    assert_eq!(session.thought_level_config_id(), None);
    assert_eq!(session.current_thinking_level(), None);
    assert!(session.thinking_level_choices().is_empty());
}

#[test]
fn thought_level_choices_flattens_groups_ignores_non_select_and_forgets_current() {
    let mut session: SessionInfo = serde_json::from_value(json!({
        "sessionId": "s2",
        "configOptions": [
            {
                "id": "thought_level_toggle",
                "category": "thought_level",
                "type": "boolean",
                "currentValue": "true"
            },
            {
                "id": "thought_level",
                "category": "thought_level",
                "type": "select",
                "currentValue": "xhigh",
                "options": [
                    {
                        "group": "standard",
                        "options": [
                            {"value": "low", "name": "Low"},
                            {"value": "high"}
                        ]
                    },
                    {"value": "xhigh", "name": "Extra"},
                    {"value": "low", "name": "Duplicate Low"}
                ]
            }
        ]
    }))
    .unwrap();

    assert_eq!(session.thought_level_config_id(), Some("thought_level"));
    assert_eq!(session.current_thinking_level(), Some("xhigh"));
    assert_eq!(
        session.thinking_level_choices(),
        vec![
            SessionThinkingChoice {
                value: "low".into(),
                name: "Low".into(),
            },
            SessionThinkingChoice {
                value: "high".into(),
                name: "high".into(),
            },
            SessionThinkingChoice {
                value: "xhigh".into(),
                name: "Extra".into(),
            },
        ]
    );

    session.forget_current_thinking_level();
    assert_eq!(session.current_thinking_level(), None);
    assert_eq!(session.thinking_level_choices().len(), 3);
}

fn sample_mcp_server() -> McpServer {
    McpServer {
        name: "docs".into(),
        command: "npx".into(),
        args: vec!["-y".into(), "docs-mcp".into()],
        env: BTreeMap::from([("MODE".into(), "ro".into())]),
        extra: Map::new(),
    }
}

#[test]
fn session_params_always_serialize_mcp_servers_and_omit_unset_optionals() {
    assert_eq!(
        serde_json::to_value(SessionNewParams::new("/work/repo")).unwrap(),
        json!({
            "cwd": "/work/repo",
            "mcpServers": [],
        })
    );
    assert_eq!(
        serde_json::to_value(SessionResumeParams::new("s1")).unwrap(),
        json!({
            "sessionId": "s1",
            "mcpServers": [],
        })
    );
    assert_eq!(
        serde_json::to_value(SessionLoadParams::new("s1")).unwrap(),
        json!({
            "sessionId": "s1",
            "mcpServers": [],
        })
    );
}

#[test]
fn session_params_serialize_non_empty_mcp_servers() {
    let expected_server = json!({
        "name": "docs",
        "command": "npx",
        "args": ["-y", "docs-mcp"],
        "env": {"MODE": "ro"},
    });

    let mut new_params = SessionNewParams::new("/work/repo");
    new_params.mcp_servers.push(sample_mcp_server());
    assert_eq!(
        serde_json::to_value(new_params).unwrap(),
        json!({
            "cwd": "/work/repo",
            "mcpServers": [expected_server.clone()],
        })
    );

    let mut resume_params = SessionResumeParams::new("s1");
    resume_params.mcp_servers.push(sample_mcp_server());
    assert_eq!(
        serde_json::to_value(resume_params).unwrap(),
        json!({
            "sessionId": "s1",
            "mcpServers": [expected_server.clone()],
        })
    );

    let mut load_params = SessionLoadParams::new("s1");
    load_params.mcp_servers.push(sample_mcp_server());
    assert_eq!(
        serde_json::to_value(load_params).unwrap(),
        json!({
            "sessionId": "s1",
            "mcpServers": [expected_server],
        })
    );
}

#[test]
fn session_params_deserialize_when_mcp_servers_field_is_absent() {
    let new_params: SessionNewParams = serde_json::from_value(json!({
        "cwd": "/work/repo",
    }))
    .unwrap();
    assert_eq!(new_params, SessionNewParams::new("/work/repo"));

    let resume_params: SessionResumeParams = serde_json::from_value(json!({
        "sessionId": "s1",
    }))
    .unwrap();
    assert_eq!(resume_params, SessionResumeParams::new("s1"));

    let load_params: SessionLoadParams = serde_json::from_value(json!({
        "sessionId": "s1",
    }))
    .unwrap();
    assert_eq!(load_params, SessionLoadParams::new("s1"));
}
