use super::*;

fn trace_summary(
    trace_id: impl Into<String>,
    completed_at_seconds: i64,
) -> crate::observability::RecentTraceSummary {
    let completed_at =
        chrono::DateTime::from_timestamp(completed_at_seconds, 0).expect("valid timestamp");
    crate::observability::RecentTraceSummary {
        trace_id: trace_id.into(),
        started_at: completed_at,
        completed_at,
        duration_us: 0,
        span_count: 1,
        dropped_spans_by_name: std::collections::BTreeMap::new(),
        dropped_spans: 0,
        error_count: 0,
    }
}

#[test]
fn trace_search_merge_deduplicates_sorts_and_applies_global_limit() {
    let recent = (0..75)
        .map(|index| trace_summary(format!("recent-{index}"), index + 200))
        .collect();
    let mut persisted = (100..200)
        .map(|index| trace_summary(format!("persisted-{index}"), index))
        .collect::<Vec<_>>();
    persisted.push(trace_summary("recent-50", 200));

    let merged = merge_trace_search_results(recent, persisted);

    assert_eq!(merged.len(), MAX_TRACE_SEARCH_RESULTS);
    assert_eq!(merged[0].trace_id, "recent-74");
    assert_eq!(merged.last().unwrap().trace_id, "persisted-175");
    assert_eq!(
        merged
            .iter()
            .filter(|trace| trace.trace_id == "recent-50")
            .count(),
        1
    );
}

#[test]
fn quarantined_runtime_db_degrades_runtime_status() {
    use crate::runtime_db::RuntimeDbProtectionState;

    let response: RuntimeStatusResponse = serde_json::from_value(json!({
        "ok": true,
        "healthy": true,
        "pid": 42,
        "home_dir": "/tmp/holon",
        "socket_path": "/tmp/holon.sock",
        "http_addr": "127.0.0.1:7878",
        "started_at": "2026-09-13T00:00:00Z",
        "config_fingerprint": "test"
    }))
    .unwrap();
    let response = apply_runtime_db_protection(
        response,
        RuntimeDbProtectionStatus {
            state: RuntimeDbProtectionState::Quarantined,
            evidence: Some("deleted-open sidecar".into()),
        },
    );

    assert!(!response.healthy);
    assert_eq!(
        serde_json::to_value(response).unwrap()["runtime_db_protection"],
        json!({
            "state": "quarantined",
            "evidence": "deleted-open sidecar"
        })
    );
}

#[test]
fn runtime_mutable_config_keys_include_reloadable_settings() {
    assert!(is_runtime_mutable_config_key("vision.default"));
    assert!(is_runtime_mutable_config_key("image_generation.default"));
    assert!(is_runtime_mutable_config_key("decision.enabled"));
    assert!(is_runtime_mutable_config_key("decision.model"));
    assert!(is_runtime_mutable_config_key("decision.local_onnx.preset"));
    assert!(is_runtime_mutable_config_key("api.csrf.trusted_origins"));
    assert!(is_runtime_mutable_config_key("local_apps.max_asset_bytes"));
    assert!(is_runtime_mutable_config_key("local_apps.csp"));
    assert!(is_runtime_mutable_config_key(
        "api.prompt.attachment_max_bytes"
    ));
    for key in [
        "runtime.daemon_disk_monitor_enabled",
        "runtime.daemon_disk_monitor_interval_secs",
        "runtime.daemon_disk_warn_free_bytes",
        "runtime.daemon_disk_warn_free_percent",
        "runtime.command_task_min_free_disk_bytes",
        "runtime.command_task_min_free_disk_percent",
    ] {
        assert!(is_runtime_mutable_config_key(key), "{key}");
    }
    assert!(!is_runtime_mutable_config_key("runtime.scheduler"));
}

#[test]
fn control_prompt_request_ignores_unknown_fields() {
    let request: ControlPromptRequest = serde_json::from_value(json!({
        "text": "hello",
        "future_field": true
    }))
    .unwrap();

    assert_eq!(request.text, "hello");
    assert_eq!(request.work_item_id, None);
    assert!(request.attachments.is_empty());
}

fn encoded(bytes: &[u8]) -> String {
    BASE64_STANDARD.encode(bytes)
}

fn inbox_files(home: &std::path::Path) -> Vec<String> {
    let inbox = home.join("media").join("inbox");
    let mut files = std::fs::read_dir(inbox)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    files.sort();
    files
}

#[test]
fn markdown_absolute_path_keeps_readable_characters_literal() {
    let path = std::path::Path::new(
            "/Users/jolestar/.holon/agents/subagent_53d58c44443eea8/media/inbox/20261213T170614639Z-1-Screenshot-2026-12-14-at-1-05-25.png",
        );
    let markdown = markdown_absolute_path(path);
    assert_eq!(markdown, path.to_string_lossy());
    assert!(!markdown.contains('%'), "unexpected encoding: {markdown}");
}

#[test]
fn markdown_absolute_path_escapes_link_breaking_characters() {
    let path = std::path::Path::new("/tmp/a b#c?d%e(f)[g]<h>`i\\j\"k.png");
    let markdown = markdown_absolute_path(path);
    assert_eq!(
        markdown,
        "/tmp/a%20b%23c%3Fd%25e%28f%29%5Bg%5D%3Ch%3E%60i%5Cj%22k.png"
    );
    let decoded = percent_encoding::percent_decode_str(&markdown)
        .decode_utf8()
        .unwrap();
    assert_eq!(decoded.as_ref(), path.to_string_lossy().as_ref());
}

#[test]
fn prompt_attachments_materialize_links_and_sanitize_file_names() {
    for (
        case,
        prompt_text,
        attachment,
        expected_suffix,
        expected_bytes,
        markdown_prefix,
        forbidden,
    ) in [
        (
            "image_markdown_preview",
            "look",
            ControlPromptAttachment::Image(ControlPromptImageAttachment {
                name: Some("diagram.png".into()),
                media_type: "image/png".into(),
                data_base64: encoded(b"png"),
            }),
            "-diagram.png",
            b"png".as_slice(),
            Some("look\n\n![diagram.png]("),
            None,
        ),
        (
            "file_plain_absolute_link",
            "read this",
            ControlPromptAttachment::File(ControlPromptFileAttachment {
                name: Some("report.pdf".into()),
                media_type: "application/pdf".into(),
                data_base64: encoded(b"%PDF-1.7"),
            }),
            "-report.pdf",
            b"%PDF-1.7",
            Some("read this\n\n[report.pdf]("),
            Some("![report.pdf]"),
        ),
        (
            "dangerous_name_stays_inside_inbox",
            "",
            ControlPromptAttachment::File(ControlPromptFileAttachment {
                name: Some("../../secret[name].md".into()),
                media_type: "text/markdown".into(),
                data_base64: encoded(b"# secret"),
            }),
            "-secret-name.md",
            b"# secret",
            None,
            None,
        ),
    ] {
        let home = tempfile::tempdir().unwrap();
        let text = control_prompt_text_with_attachments(
            home.path(),
            ControlPromptRequest {
                text: prompt_text.into(),
                expected_incarnation: None,
                work_item_id: None,
                attachments: vec![attachment],
                client_request_id: None,
            },
            crate::config::DEFAULT_PROMPT_ATTACHMENT_MAX_BYTES,
        )
        .unwrap_or_else(|err| panic!("case={case}: unexpected error: {err}"))
        .text;

        let files = inbox_files(home.path());
        assert_eq!(files.len(), 1, "case={case}");
        assert!(
            files[0].ends_with(expected_suffix),
            "case={case}: {}",
            files[0]
        );
        let absolute_path = home.path().join("media").join("inbox").join(&files[0]);
        assert_eq!(
            std::fs::read(&absolute_path).unwrap(),
            expected_bytes,
            "case={case}"
        );
        if let Some(prefix) = markdown_prefix {
            assert!(
                text.contains(&format!(
                    "{prefix}{})",
                    markdown_absolute_path(&absolute_path)
                )),
                "case={case}: {text}"
            );
        }
        if let Some(disallowed) = forbidden {
            assert!(!text.contains(disallowed), "case={case}: {text}");
        }
        assert!(!home.path().join("secret[name].md").exists(), "case={case}");
    }
}

#[test]
fn control_prompt_records_structured_materialized_attachments_in_message_metadata() {
    let home = tempfile::tempdir().unwrap();
    let png_bytes = b"\x89PNG\r\n\x1a\npayload";
    let materialized = control_prompt_text_with_attachments(
        home.path(),
        ControlPromptRequest {
            text: "look at this screenshot".into(),
            expected_incarnation: None,
            work_item_id: None,
            attachments: vec![
                ControlPromptAttachment::Image(ControlPromptImageAttachment {
                    name: Some("screen.png".into()),
                    media_type: "image/png".into(),
                    data_base64: base64::engine::general_purpose::STANDARD.encode(png_bytes),
                }),
                ControlPromptAttachment::File(ControlPromptFileAttachment {
                    name: Some("notes.txt".into()),
                    media_type: "text/plain; charset=utf-8".into(),
                    data_base64: base64::engine::general_purpose::STANDARD.encode(b"hello"),
                }),
            ],
            client_request_id: Some("req-att-1".into()),
        },
        crate::config::DEFAULT_PROMPT_ATTACHMENT_MAX_BYTES,
    )
    .unwrap();

    assert_eq!(materialized.attachments.len(), 2);
    assert_eq!(materialized.attachments[0].kind, "image");
    assert!(materialized.attachments[0]
        .relative_path
        .starts_with("media/inbox/"));
    assert!(materialized.attachments[0].relative_path.ends_with(".png"));
    assert_eq!(
        materialized.attachments[0].media_type.as_deref(),
        Some("image/png")
    );
    assert_eq!(
        materialized.attachments[0].name.as_deref(),
        Some("screen.png")
    );

    assert_eq!(materialized.attachments[1].kind, "file");
    assert!(materialized.attachments[1]
        .relative_path
        .starts_with("media/inbox/"));
    assert_eq!(
        materialized.attachments[1].media_type.as_deref(),
        Some("text/plain")
    );
    assert_eq!(
        materialized.attachments[1].name.as_deref(),
        Some("notes.txt")
    );

    let prepare = |declaration| {
        crate::runtime::AgentMessageDeliveryService::prepare_operator_control_prompt(
            crate::types::AgentMessageSendRequest {
                target_agent_id: "acp-1".into(),
                content: MessageBody::Text {
                    text: "look at this screenshot".into(),
                },
                client_idempotency_key: "req-att-1".into(),
                correlation_id: None,
                causation_id: None,
                requested_priority: Some(Priority::Interject),
                forward: false,
                reply_context_id: None,
            },
            crate::types::AgentMessageCallerContext {
                caller_principal: "operator".into(),
                caller_agent_id: None,
                principal_kind: crate::types::AgentMessagePrincipalKind::Operator,
                route: "operator_control".into(),
                origin: MessageOrigin::Operator {
                    actor_id: None,
                    actor_display_name: None,
                },
                authority_class: AuthorityClass::OperatorInstruction,
                delivery_surface: MessageDeliverySurface::HttpControlPrompt,
                admission_context: AdmissionContext::LocalProcess,
                current_turn_id: None,
                current_task_id: None,
                current_work_item_id: None,
                inherited_routing_context: None,
                routing_activation_id: None,
            },
            None,
            materialized.text.clone(),
            None,
            Some("req-att-1".into()),
            23,
            materialized.attachments.clone(),
            ("user:session-owner".into(), declaration),
        )
        .unwrap()
    };

    let anonymous = prepare(None);
    let plain = anonymous.message().metadata.as_ref().unwrap();
    assert_eq!(plain["operator_principal"], "user:session-owner");
    assert!(plain.get("declared_caller_agent_id").is_none());
    let prepared = prepare(Some("local-agent"));
    assert_eq!(prepared.delivery_id(), anonymous.delivery_id());
    assert_eq!(prepared.message().origin, anonymous.message().origin);
    let route = prepared.message().routing_context.as_ref().unwrap();
    assert!(route.sender_agent_id.is_none());
    assert!(route.reply_to_agent_id.is_none());
    let meta = prepared
        .message()
        .metadata
        .as_ref()
        .expect("message metadata");
    assert_eq!(meta["operator_principal"], "user:session-owner");
    assert_eq!(meta["declared_caller_agent_id"], "local-agent");
    let recorded = meta["materialized_attachments"]
        .as_array()
        .expect("materialized_attachments array");
    assert_eq!(recorded.len(), 2);
    assert_eq!(recorded[0]["kind"], "image");
    assert_eq!(
        recorded[0]["relative_path"],
        materialized.attachments[0].relative_path
    );
    assert_eq!(recorded[0]["media_type"], "image/png");
    assert_eq!(recorded[0]["name"], "screen.png");
}

#[test]
fn file_attachment_infers_extension_from_media_type_or_uses_bin() {
    assert_eq!(
        file_extension_for_attachment(Some("README"), "text/markdown; charset=utf-8"),
        "md"
    );
    assert_eq!(
        file_extension_for_attachment(Some("blob"), "application/octet-stream"),
        "bin"
    );
    assert_eq!(
        file_extension_for_attachment(Some("../../src/main.rs"), "text/plain"),
        "rs"
    );
}

#[test]
fn file_attachment_rejects_empty_content() {
    let home = tempfile::tempdir().unwrap();
    let error = control_prompt_text_with_attachments(
        home.path(),
        ControlPromptRequest {
            text: String::new(),
            expected_incarnation: None,
            work_item_id: None,
            attachments: vec![ControlPromptAttachment::File(ControlPromptFileAttachment {
                name: Some("empty.txt".into()),
                media_type: "text/plain".into(),
                data_base64: encoded(b""),
            })],
            client_request_id: None,
        },
        crate::config::DEFAULT_PROMPT_ATTACHMENT_MAX_BYTES,
    )
    .unwrap_err();

    assert!(error.to_string().contains("file attachment 1 is empty"));
}

#[test]
fn prompt_attachments_honor_configured_limit_and_cleanup_on_failure() {
    for kind in ["image", "file"] {
        let attachment = |bytes: &[u8]| {
            if kind == "image" {
                ControlPromptAttachment::Image(ControlPromptImageAttachment {
                    name: Some("test.png".into()),
                    media_type: "image/png".into(),
                    data_base64: encoded(bytes),
                })
            } else {
                ControlPromptAttachment::File(ControlPromptFileAttachment {
                    name: Some("test.txt".into()),
                    media_type: "text/plain".into(),
                    data_base64: encoded(bytes),
                })
            }
        };
        let request = |attachments| ControlPromptRequest {
            text: String::new(),
            expected_incarnation: None,
            work_item_id: None,
            attachments,
            client_request_id: None,
        };
        let home = tempfile::tempdir().unwrap();
        let accepted =
            control_prompt_text_with_attachments(home.path(), request(vec![attachment(b"abc")]), 3)
                .unwrap();
        assert_eq!(std::fs::read(&accepted.created_paths[0]).unwrap(), b"abc");
        remove_materialized_control_prompt_attachments(&accepted.created_paths);

        let error = control_prompt_text_with_attachments(
            home.path(),
            request(vec![attachment(b"abc"), attachment(b"abcd")]),
            3,
        )
        .unwrap_err();
        assert!(error
            .to_string()
            .contains(&format!("{kind} attachment 2 exceeds 3 bytes")));
        assert!(inbox_files(home.path()).is_empty());
    }
}

#[test]
fn prompt_attachment_default_accepts_64_mib_and_rejects_one_byte_more() {
    let max_bytes = crate::config::DEFAULT_PROMPT_ATTACHMENT_MAX_BYTES;
    for size in [max_bytes, max_bytes + 1] {
        let data = encoded(&vec![b'x'; size as usize]);
        let result = decode_control_prompt_attachment("file", 1, &data, max_bytes);
        if size == max_bytes {
            assert_eq!(result.unwrap().len() as u64, max_bytes);
        } else {
            assert!(result.unwrap_err().to_string().contains("exceeds"));
        }
    }
}
