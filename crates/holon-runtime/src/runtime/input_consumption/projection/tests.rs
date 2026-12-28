use super::*;
use crate::types::Priority;

fn evidence(body: &str) -> MessageEnvelope {
    MessageEnvelope::new(
        "default",
        MessageKind::WebhookEvent,
        MessageOrigin::Webhook {
            source: "fixture".into(),
            event_type: None,
        },
        AuthorityClass::ExternalEvidence,
        Priority::Normal,
        MessageBody::Text { text: body.into() },
    )
}

fn required_reply(body: &str) -> MessageEnvelope {
    let mut message = MessageEnvelope::new(
        "default",
        MessageKind::InternalFollowup,
        MessageOrigin::Task {
            task_id: "waiting-task".into(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Normal,
        MessageBody::Text { text: body.into() },
    )
    .with_admission(
        crate::types::MessageDeliverySurface::RuntimeSystem,
        crate::types::AdmissionContext::RuntimeOwned,
    );
    message.correlation_id = Some("waiting-task".into());
    message.metadata = Some(serde_json::json!({
        "agent_message_delivery": {
            "delivery_id": "request-delivery",
            "caller_agent_id": "waiting-sender",
        },
        "agent_message_reply_expectation": {
            "mode": "required",
            "sender_agent_id": "waiting-sender",
            "waiting_task_id": "waiting-task",
            "request_message_id": message.id,
            "request_delivery_id": "request-delivery",
        },
    }));
    message
}

// Independent byte-shape oracle from the original owning formatter.
fn original_item(message: &MessageEnvelope, preview: Option<usize>) -> Result<IdleInputBatchItem> {
    let source_ref = format!("message:{}", message.id);
    let body = super::super::message_text(&message.body);
    let content_version = format!(
        "sha256:{:x}",
        Sha256::digest(serde_json::to_vec(&message.body)?)
    );
    let provenance = serde_json::to_string(&serde_json::json!({
        "projection_version": 1,
        "content_version": content_version,
        "id": message.id,
        "agent_id": message.agent_id,
        "created_at": message.created_at,
        "kind": message.kind,
        "origin": message.origin,
        "authority_class": message.effective_authority_class(),
        "priority": message.priority,
        "delivery_surface": message.delivery_surface,
        "admission_context": message.admission_context,
        "work_item_id": message.work_item_id,
        "task_id": message.task_id,
        "routing_context": message.routing_context,
        "source_refs": message.source_refs,
        "correlation_id": message.correlation_id,
        "causation_id": message.causation_id,
        "full_metadata_source_ref": source_ref,
    }))?;
    let reply = crate::context::render_message_reply_expectation_context(message)
        .map(|text| format!("{text}\n"))
        .unwrap_or_default();
    let prefix = format!(
        "- reply_context_id: {}\n  source_ref: {source_ref}\n  provenance: {provenance}\n{reply}",
        message.id,
    );
    let rendered = match preview {
        None => format!("{prefix}  representation: full\n  body:\n{body}\n"),
        Some(chars) => {
            let body: String = body.chars().take(chars).collect();
            format!(
                "{prefix}  representation: bounded_preview\n  body preview:\n{body}\n[bounded preview; original not fully read; retrieve with MemoryGet({source_ref})]\n"
            )
        }
    };
    Ok(IdleInputBatchItem {
        message_id: message.id.clone(),
        source_ref,
        rendered,
    })
}

fn rendered_bytes(items: &[ProjectionView<'_>]) -> Result<usize> {
    items.iter().try_fold(0usize, |bytes, item| {
        bytes
            .checked_add(item.rendered.measure()?.0)
            .ok_or_else(material_overflow)
    })
}

#[test]
fn prepared_projection_matches_original_bytes_for_all_body_shapes() -> Result<()> {
    let bodies = [
        MessageBody::Text {
            text: String::new(),
        },
        MessageBody::Text {
            text: "a更正🙂\n\"\\\0".into(),
        },
        MessageBody::Json {
            value: serde_json::json!({"z": [null, "更正🙂"], "a": {"quote": "\\\""}}),
        },
        MessageBody::Brief {
            title: Some("not part of the visible body".into()),
            text: "brief更正🙂\n".into(),
            attachments: Some(Vec::new()),
        },
    ];
    let origins = [
        MessageOrigin::Operator {
            actor_id: Some("actor".into()),
            actor_display_name: Some("显示🙂".into()),
        },
        MessageOrigin::Channel {
            channel_id: "channel".into(),
            sender_id: Some("sender".into()),
        },
        MessageOrigin::Webhook {
            source: "fixture".into(),
            event_type: Some("changed".into()),
        },
        MessageOrigin::Callback {
            descriptor_id: "callback".into(),
            source: Some("source".into()),
        },
        MessageOrigin::Timer {
            timer_id: "timer".into(),
        },
        MessageOrigin::System {
            subsystem: "fixture".into(),
        },
        MessageOrigin::Task {
            task_id: "waiting-task".into(),
        },
    ];
    for body in bodies {
        for origin in &origins {
            let mut message = required_reply("");
            message.authority_class = AuthorityClass::ExternalEvidence;
            message.body = body.clone();
            message.origin = origin.clone();
            message.work_item_id = Some("work".into());
            message.task_id = Some("task".into());
            message.source_refs.insert("z".into(), "last".into());
            message.source_refs.insert("a".into(), "first".into());
            message.routing_context = Some(serde_json::from_value(serde_json::json!({
                "message_id": message.id,
                "sender_agent_id": "sender",
                "recipient_agent_id": "default",
                "reply_to_agent_id": "reply",
                "correlation_id": "correlation",
                "in_reply_to_message_id": "original",
                "original_sender_agent_id": "first-sender",
                "original_reply_to_agent_id": "first-reply",
            }))?);
            let source = PreparedProjection::new(&message)?;
            let full = original_item(&message, None)?;
            assert_eq!(source.full().rendered.to_string(), full.rendered);
            assert_eq!(
                source.full().rendered.measure()?,
                (full.rendered.len(), full.rendered.chars().count())
            );
            assert_eq!(project_item(&message, usize::MAX, usize::MAX)?, Some(full));
            if source.preview_limit.is_some() {
                for chars in [0, 1, source.body_chars.saturating_sub(1)] {
                    let expected = original_item(&message, Some(chars))?;
                    assert_eq!(
                        source.preview(chars).rendered.to_string(),
                        expected.rendered
                    );
                    validate_projection(&message, &expected)?;
                }
            }
        }
    }
    Ok(())
}

#[test]
fn group_trials_borrow_bodies() -> Result<()> {
    let first = evidence(&"更正🙂\n".repeat(4096));
    let reply = required_reply("complete instruction");
    let body = match &first.body {
        MessageBody::Text { text } => text.as_ptr(),
        _ => unreachable!(),
    };
    let mut checks = 0;
    let sources = [
        PreparedProjection::new(&first)?,
        PreparedProjection::new(&reply)?,
    ];
    assert!(matches!(&sources[0].body, Cow::Borrowed(_)));
    let limit =
        sources[0].preview(0).rendered.measure()?.0 + sources[1].full().rendered.measure()?.0 + 37;
    let items = fit_group(&sources, |items| {
        checks += 1;
        assert_eq!(items[0].rendered.0[2].as_ptr(), body);
        Ok(rendered_bytes(items)? <= limit)
    })?
    .expect("complete reply and a bounded first source fit");
    assert!(checks > 4);
    assert!(items[0].rendered.contains("bounded_preview"));
    assert_eq!(items[1], original_item(&reply, None)?);
    Ok(())
}

#[test]
fn group_greedy_unicode_boundary_and_source_drift_are_preserved() -> Result<()> {
    let first = evidence(&"🙂更正".repeat(128));
    let reply = required_reply("complete instruction");
    let sources = [
        PreparedProjection::new(&first)?,
        PreparedProjection::new(&reply)?,
    ];
    let minimum =
        sources[0].preview(0).rendered.measure()?.0 + sources[1].full().rendered.measure()?.0;
    let items = fit_group(&sources, |items| Ok(rendered_bytes(items)? <= minimum + 4))?
        .expect("one complete Unicode scalar fits");
    assert_eq!(items[0], original_item(&first, Some(1))?);
    assert_eq!(items[1], original_item(&reply, None)?);
    assert!(fit_group(&sources, |items| Ok(rendered_bytes(items)? < minimum))?.is_none());
    let directory = tempfile::tempdir()?;
    let storage = AppStorage::new_for_test(directory.path())?;
    storage.append_message(&first)?;
    let mut changed = first.clone();
    changed.body = MessageBody::Text {
        text: "different body".into(),
    };
    let mut changed_owner = first.clone();
    changed_owner.work_item_id = Some("different owner".into());
    let mut changed_refs = first.clone();
    changed_refs
        .source_refs
        .insert("source".into(), "changed".into());
    let mut changed_origin = first.clone();
    changed_origin.origin = MessageOrigin::Task {
        task_id: "different task".into(),
    };
    let mut changed_route = first.clone();
    changed_route.routing_context = Some(serde_json::from_value(serde_json::json!({
        "message_id": first.id,
        "recipient_agent_id": "different recipient",
    }))?);
    let mut changed_authority = first.clone();
    changed_authority.authority_class = AuthorityClass::RuntimeInstruction;
    for changed in [
        changed,
        changed_owner,
        changed_refs,
        changed_origin,
        changed_route,
        changed_authority,
    ] {
        assert!(persisted_group(&storage, &[changed], |_| {
            panic!("changed source must be rejected before capacity trials")
        })?
        .is_none());
    }
    Ok(())
}

#[tokio::test]
async fn qualified_projection_rechecks_source_in_each_idle_read() -> Result<()> {
    let harness = crate::runtime::tests::support::LifecycleHarness::new();
    let runtime = harness.runtime();
    runtime.await_initial_resources().await;
    let _refresh = runtime.hold_resource_refresh_for_test().await?;
    let message = evidence("qualified source 更正🙂");
    runtime.enqueue(message.clone()).await?;
    let loan = runtime.with_idle_read(None, |read| {
        Ok(read
            .shared_message(&message.id)?
            .expect("qualified Message"))
    })?;
    let selected = runtime
        .with_idle_read(None, |read| {
            let mut changed = (*loan).clone();
            changed.body = MessageBody::Text {
                text: "changed body".into(),
            };
            assert!(qualified_item_after(read, &changed, usize::MAX, usize::MAX, "",)?.is_none());
            qualified_group(read, std::slice::from_ref(&loan), |_| Ok(true))
        })?
        .expect("unchanged source is freshly qualified in the second allowance");
    assert_eq!(selected, vec![original_item(&loan, None)?]);
    Ok(())
}

#[test]
fn reply_expectation_is_required_and_charged_in_full_and_preview() -> Result<()> {
    let mut message = required_reply("request");
    let contract = crate::context::render_message_reply_expectation_context(&message).unwrap();
    let full = project_item(&message, usize::MAX, usize::MAX)?.unwrap();
    assert!(full.rendered.contains(&contract));
    let cost = estimate_text_tokens(&full.rendered);
    assert_eq!(
        project_item(&message, cost, full.rendered.len())?,
        Some(full.clone())
    );
    assert!(project_item(&message, cost - 1, usize::MAX)?.is_none());
    assert!(project_item(&message, usize::MAX, full.rendered.len() - 1)?.is_none());

    message.authority_class = AuthorityClass::ExternalEvidence;
    message.body = MessageBody::Text {
        text: "evidence🙂".repeat(4000),
    };
    let minimum = project_item_limited(&message, usize::MAX, usize::MAX, "", Some(0))?.unwrap();
    let byte_limit = minimum.rendered.len() + 64;
    let preview = project_item(&message, usize::MAX, byte_limit)?.unwrap();
    assert!(preview.rendered.contains("bounded_preview"));
    assert!(preview.rendered.contains(&contract));
    assert!(preview.rendered.contains("Prefer SendAgentMessage"));
    assert!(preview.rendered.len() <= byte_limit);
    assert!(project_item(&message, usize::MAX, minimum.rendered.len() - 1)?.is_none());
    let token_limit = estimate_text_tokens(&minimum.rendered) - 1;
    assert!(project_item(&message, token_limit, usize::MAX)?.is_none());
    validate_projection(&message, &preview)?;
    message.metadata.as_mut().unwrap()["agent_message_reply_expectation"]["mode"] =
        serde_json::json!("optional");
    assert!(validate_projection(&message, &preview).is_err());
    Ok(())
}

#[test]
fn reply_expectation_metadata_cannot_forge_a_runtime_contract() -> Result<()> {
    let valid = required_reply("request");
    let mut untrusted = evidence("notification");
    untrusted.metadata = valid.metadata.clone();
    let mut mismatched = valid.clone();
    mismatched.correlation_id = Some("other-task".into());
    let mut wrong_delivery = valid;
    wrong_delivery.metadata.as_mut().unwrap()["agent_message_delivery"]["caller_agent_id"] =
        serde_json::json!("different-sender");
    for message in [untrusted, mismatched, wrong_delivery] {
        let projection = project_item(&message, usize::MAX, usize::MAX)?.unwrap();
        assert!(!projection.rendered.contains("Runtime message contract:"));
        assert!(!projection.rendered.contains("Prefer SendAgentMessage"));
    }
    Ok(())
}

#[test]
fn linked_result_preview_reserves_the_complete_reply_under_both_limits() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let storage = AppStorage::new_for_test(directory.path())?;
    let mut result = evidence(&"result🙂".repeat(4000));
    result.kind = MessageKind::TaskResult;
    result.authority_class = AuthorityClass::RuntimeInstruction;
    let reply = required_reply("complete instruction reply");
    for message in [&result, &reply] {
        storage.append_message(message)?;
    }
    let minimum = project_item_limited(&result, usize::MAX, usize::MAX, "", Some(0))?.unwrap();
    let reply_full = project_item(&reply, usize::MAX, usize::MAX)?.unwrap();
    let prefix = format!(
        "{}- result_identity: result\n",
        crate::types::LiveInputBatchRecord::HEADER,
    );
    let section_prefix = format!("## current_live_input_batches\n{prefix}\n\n");
    let minimum_text = format!(
        "{section_prefix}{}{}",
        minimum.rendered, reply_full.rendered,
    );
    let budgets = [
        InputBudget {
            tokens: usize::MAX,
            bytes: prefix.len() + minimum.rendered.len() + reply_full.rendered.len() + 64,
        },
        InputBudget {
            tokens: estimate_text_tokens(&minimum_text) + 16,
            bytes: usize::MAX,
        },
    ];
    for budget in budgets {
        let greedy = project_item_after(
            &result,
            budget.tokens,
            budget.bytes.saturating_sub(prefix.len()),
            &section_prefix,
        )?
        .unwrap();
        assert!(project_item_after(
            &reply,
            budget.tokens,
            budget
                .bytes
                .saturating_sub(prefix.len() + greedy.rendered.len()),
            &format!("{section_prefix}{}", greedy.rendered),
        )?
        .is_none());
        let items = persisted_group(&storage, &[result.clone(), reply.clone()], |items| {
            let text = format!("{prefix}{}{}", items[0].rendered, items[1].rendered);
            Ok(text.len() <= budget.bytes && budget.fits("current_live_input_batches", &text))
        })?
        .expect("result preview and complete reply fit together");
        assert!(items[0].rendered.contains("bounded_preview"));
        assert_eq!(items[1], reply_full);
        validate_projection(&result, &items[0])?;
        validate_projection(&reply, &items[1])?;
    }
    Ok(())
}

#[test]
fn compact_is_utf8_safe_versioned_and_keeps_provenance() -> Result<()> {
    let message = evidence(&"更正🙂".repeat(4000));
    let compact = project_item(&message, 400, 1600)?.unwrap();
    assert!(compact.rendered.len() <= 1600);
    assert!(estimate_text_tokens(&compact.rendered) <= 400);
    for required in [
        "bounded_preview",
        "projection_version",
        "content_version",
        "sha256:",
        "authority_class",
        "routing_context",
        "work_item_id",
        "agent_id",
        "original not fully read",
    ] {
        assert!(compact.rendered.contains(required), "{required}");
    }
    assert!(compact.rendered.contains(&compact.source_ref));
    Ok(())
}

#[test]
fn routed_instruction_only_accepts_a_full_body_or_a_bare_reference() -> Result<()> {
    let mut message = required_reply(&"指令".repeat(6000));
    message.origin = MessageOrigin::System {
        subsystem: "agent_message".into(),
    };
    message.routing_context = Some(serde_json::from_value(serde_json::json!({
        "message_id": message.id,
        "sender_agent_id": "waiting-sender",
        "recipient_agent_id": "default",
        "reply_to_agent_id": "waiting-sender",
        "in_reply_to_message_id": "request",
    }))?);
    let reference = original_item(&message, Some(0))?;
    let budget = reference.rendered.len() + 128;
    assert_eq!(
        project_item(&message, usize::MAX, budget)?,
        Some(reference.clone())
    );
    validate_projection(&message, &reference)?;
    assert!(validate_projection(&message, &original_item(&message, Some(1))?).is_err());
    assert!(project_item(&message, usize::MAX, reference.rendered.len() - 1)?.is_none());
    message
        .routing_context
        .as_mut()
        .unwrap()
        .original_sender_agent_id = Some("other".into());
    assert!(project_item(&message, usize::MAX, budget)?.is_none());
    let route = message.routing_context.as_mut().unwrap();
    route.original_sender_agent_id = None;
    route.in_reply_to_message_id = None;
    assert!(project_item(&message, usize::MAX, budget)?.is_none());
    Ok(())
}

#[test]
fn no_projection_can_discard_metadata_or_shorten_instructions() -> Result<()> {
    let mut message = evidence(&"instruction".repeat(1000));
    assert!(project_item(&message, 1, usize::MAX)?.is_none());
    message.authority_class = AuthorityClass::OperatorInstruction;
    message.origin = MessageOrigin::Operator {
        actor_id: None,
        actor_display_name: None,
    };
    assert!(project_item(&message, 400, 1600)?.is_none());
    message.origin = MessageOrigin::System {
        subsystem: "fixture".into(),
    };
    message.authority_class = AuthorityClass::RuntimeInstruction;
    assert!(project_item(&message, 400, 1600)?.is_none());
    Ok(())
}

#[test]
fn section_rounding_is_shared_at_unicode_exact_minimum() -> Result<()> {
    let mut message = evidence("更正🙂");
    message.authority_class = AuthorityClass::OperatorInstruction;
    let prefix = format!("## current_input\n{BATCH_HEADER}\n\n");
    let full = project_item(&message, usize::MAX, usize::MAX)?.unwrap();
    let tokens = estimate_text_tokens(&format!(
        "## current_input\n{BATCH_HEADER}{}\n\n",
        full.rendered
    ));
    assert_eq!(
        project_item_after(&message, tokens, usize::MAX, &prefix)?,
        Some(full)
    );
    assert!(project_item_after(&message, tokens - 1, usize::MAX, &prefix)?.is_none());
    Ok(())
}

#[test]
fn projections_bind_content_version_and_entire_reply_route() -> Result<()> {
    let message = evidence(&"evidence🙂".repeat(1000));
    let item = project_item(&message, 400, 1600)?.unwrap();
    validate_projection(&message, &item)?;
    let mut changed = message.clone();
    changed.body = crate::types::MessageBody::Text {
        text: "changed".into(),
    };
    assert!(validate_projection(&changed, &item).is_err());
    changed = message.clone();
    changed.work_item_id = Some("other-owner".into());
    assert!(validate_projection(&changed, &item).is_err());
    let mut forged = item;
    forged.rendered = forged
        .rendered
        .replace("body preview:\n", "body preview:\nforged");
    assert!(validate_projection(&message, &forged).is_err());
    Ok(())
}
