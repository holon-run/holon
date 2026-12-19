use super::*;
use holon_domain::{AuthorityClass, MessageBody, MessageKind, MessageOrigin, Priority};

const TITLE: &str = "Previously received terminal task results admitted to this execution (each result identity appears once):";
const CANDIDATE_HEADER: &str = "\n- result_identity: B\n  task_id: trial\n  task_status: completed\n  owner: agent_lifecycle\n  parent_turn_id: parent\n  rejoin_generation: 1";

fn message(id: &str, body: &str) -> MessageEnvelope {
    let mut message = MessageEnvelope::new(
        "default",
        MessageKind::TaskResult,
        MessageOrigin::Task {
            task_id: "trial".into(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Normal,
        MessageBody::Text { text: body.into() },
    );
    message.id = id.into();
    message
}

fn batch_item(id: &str, body: &str) -> IdleInputBatchItem {
    IdleInputBatchItem {
        message_id: id.into(),
        source_ref: format!("message:{id}"),
        rendered: body.into(),
    }
}

fn candidate(source: &TaskRejoinSource) -> TaskResultHeader<'_> {
    TaskResultHeader {
        result_identity: "B",
        task_id: "trial",
        task_status: "completed",
        work_item_id: None,
        source,
        rejoin_generation: 1,
    }
}

fn retained(
    identity: &str,
    body: &str,
    source: (&str, &str),
    reply: (&str, &str),
) -> PendingTaskResultPreview {
    PendingTaskResultPreview {
        result_identity: identity.into(),
        task_id: format!("task-{identity}"),
        work_item_id: None,
        lines: vec![body.into(), source.1.into(), reply.1.into()],
        source_id: Some(source.0.into()),
        source_lines: 1..2,
        reply_id: Some(reply.0.into()),
        reply_ref_line: None,
        reply_lines: 2..3,
    }
}

fn render_mixed(
    retained: &[PendingTaskResultPreview],
    current: &MessageEnvelope,
    entry: PendingTaskResultPreviewEntry<'_>,
    excluded: &BTreeSet<String>,
) -> String {
    let mut rendered = String::new();
    write_pending_task_result_preview_entries(
        &mut rendered,
        retained
            .iter()
            .map(PendingTaskResultPreviewEntry::Retained)
            .chain(std::iter::once(entry)),
        retained.len() + 1,
        current,
        excluded,
        None,
    )
    .unwrap();
    rendered
}

#[test]
fn empty_preview_has_no_title_or_cost() {
    let current = message("anchor", "");
    assert_eq!(
        render_pending_task_result_previews(std::iter::empty(), &current),
        None
    );
    assert_eq!(
        pending_task_results_preview_measure(std::iter::empty(), &current),
        (0, 0)
    );
}

#[test]
fn first_result_body_wins_and_duplicate_cannot_claim_message_ids() {
    let current = message("anchor", "");
    let pending = [
        retained(
            "A",
            "first A",
            ("a-source", "A source"),
            ("a-reply", "A reply"),
        ),
        retained(
            "A",
            "duplicate A body",
            ("b-source", "duplicate source"),
            ("b-reply", "duplicate reply"),
        ),
    ];
    let source = TaskRejoinSource::ParentTurn {
        parent_turn_id: "parent".into(),
    };
    let record = candidate(&source);
    let b_source = batch_item("b-source", "B source");
    let b_reply = batch_item("b-reply", "B reply");
    let source = (&b_source).into();
    let reply = Some((&b_reply).into());
    let expected =
        format!("{TITLE}\nfirst A\nA source\nA reply{CANDIDATE_HEADER}\nB source\nB reply");
    let render = |record| {
        render_mixed(
            &pending,
            &current,
            PendingTaskResultPreviewEntry::Projected {
                record,
                source,
                reply,
            },
            &BTreeSet::new(),
        )
    };
    assert_eq!(render(record), expected);
    assert_eq!(
        measure_with_projected_result(pending.iter(), &current, record, source, reply),
        (expected.len(), expected.chars().count())
    );

    let repeated = TaskResultHeader {
        result_identity: "A",
        ..record
    };
    let expected = format!("{TITLE}\nfirst A\nA source\nA reply");
    assert_eq!(render(repeated), expected);
    assert_eq!(
        measure_with_projected_result(pending.iter(), &current, repeated, source, reply),
        (expected.len(), expected.chars().count())
    );
}

#[test]
fn shared_message_ids_keep_first_body_within_and_across_results() {
    let current = message("anchor", "");
    let prior = retained(
        "A",
        "result A",
        ("one", "first source"),
        ("two", "first reply"),
    );
    let origin = TaskRejoinSource::ParentTurn {
        parent_turn_id: "parent".into(),
    };
    let record = candidate(&origin);
    for (case, source_id, reply_id, bodies) in [
        ("same role", "one", Some("two"), ""),
        ("cross role", "two", Some("one"), ""),
        ("same entry", "new", Some("new"), "\nB source"),
        ("no reply", "new", None, "\nB source"),
    ] {
        let source = batch_item(source_id, "B source");
        let reply = reply_id.map(|id| batch_item(id, "B reply"));
        let expected =
            format!("{TITLE}\nresult A\nfirst source\nfirst reply{CANDIDATE_HEADER}{bodies}");
        assert_eq!(
            render_mixed(
                std::slice::from_ref(&prior),
                &current,
                PendingTaskResultPreviewEntry::Projected {
                    record,
                    source: (&source).into(),
                    reply: reply.as_ref().map(Into::into),
                },
                &BTreeSet::new(),
            ),
            expected,
            "{case}: projected"
        );
        let retained =
            pending_task_result_preview(record, None, None, Some(&source), reply.as_ref());
        assert_eq!(
            render_pending_task_result_previews([&prior, &retained].into_iter(), &current).unwrap(),
            expected,
            "{case}: retained"
        );
    }
}

#[test]
fn current_and_explicit_exclusions_hide_only_message_bodies() {
    let origin = TaskRejoinSource::ParentTurn {
        parent_turn_id: "parent".into(),
    };
    let record = candidate(&origin);
    let source = batch_item("source", "source body");
    let reply = batch_item("reply", "reply body");
    let retained = [pending_task_result_preview(
        record,
        None,
        None,
        Some(&source),
        Some(&reply),
    )];
    let entry = PendingTaskResultPreviewEntry::Projected {
        record,
        source: (&source).into(),
        reply: Some((&reply).into()),
    };
    for (anchor, exclusions, bodies) in [
        ("anchor", &[][..], "\nsource body\nreply body"),
        ("source", &[][..], "\nreply body"),
        ("reply", &[][..], "\nsource body"),
        ("anchor", &["source"][..], "\nreply body"),
        ("anchor", &["reply"][..], "\nsource body"),
        ("source", &["reply"][..], ""),
    ] {
        let current = message(anchor, "");
        let excluded = exclusions
            .iter()
            .map(|id| (*id).into())
            .collect::<BTreeSet<_>>();
        let expected = format!("{TITLE}{CANDIDATE_HEADER}{bodies}");
        let case = format!("anchor={anchor}, excluded={exclusions:?}");
        assert_eq!(
            render_pending_task_result_previews_excluding(retained.iter(), &current, &excluded)
                .unwrap(),
            expected,
            "{case}: retained"
        );
        assert_eq!(
            render_mixed(&[], &current, entry, &excluded),
            expected,
            "{case}: projected"
        );
        if excluded.is_empty() {
            assert_eq!(
                measure_with_projected_result(
                    std::iter::empty(),
                    &current,
                    record,
                    (&source).into(),
                    Some((&reply).into())
                ),
                (expected.len(), expected.chars().count()),
                "{case}: projected measure"
            );
        }
    }
}

#[test]
fn mixed_preview_preserves_legacy_retrieval_and_measures_unicode_exactly() {
    let current = message("anchor", "");
    let parent = TaskRejoinSource::ParentTurn {
        parent_turn_id: "parent".into(),
    };
    let legacy = pending_task_result_preview(
        TaskResultHeader {
            result_identity: "A",
            ..candidate(&parent)
        },
        Some(&message("legacy", "legacy source")),
        None,
        None,
        None,
    );
    let command = TaskRejoinSource::CommandCreation {
        command_creation_id: " création\u{85}你好 ".into(),
    };
    let record = TaskResultHeader {
        result_identity: "  résultat\u{a0}你好\n🙂  ",
        task_id: "\t任务\r\né\u{2003}🙂 ",
        task_status: " 完成\u{2028}é ",
        work_item_id: Some("  任务\n原样  "),
        rejoin_generation: u64::MAX,
        ..candidate(&command)
    };
    let source = batch_item("source", "  source: é\u{a0}你好\n🙂\tkeep whitespace\r\n");
    let reply = batch_item("reply", "\nréponse: 你好🙂\n");
    let retained = pending_task_result_preview(record, None, None, Some(&source), Some(&reply));
    let expected = [
        TITLE,
        concat!(
            "\n- result_identity: A\n  task_id: trial\n  task_status: completed",
            "\n  owner: agent_lifecycle\n  summary: legacy source",
            "\n  retrieval: use TaskStatus with task_id=trial for exact lifecycle/result evidence; read only confirmed output refs/files boundedly",
            "\n- result_identity: résultat 你好 🙂\n  task_id: 任务 é 🙂\n  task_status: 完成 é",
            "\n  owner: work_item:  任务\n原样  \n  command_creation_id: création 你好",
            "\n  rejoin_generation: 18446744073709551615",
            "\n  source: é\u{a0}你好\n🙂\tkeep whitespace\r\n\n\nréponse: 你好🙂\n",
        ),
    ].concat();
    let counts = (expected.len(), expected.chars().count());
    assert!(
        counts.0 > counts.1,
        "Unicode fixture must distinguish bytes from characters"
    );
    let pending = [legacy];
    let source = (&source).into();
    let reply = Some((&reply).into());
    assert_eq!(
        render_mixed(
            &pending,
            &current,
            PendingTaskResultPreviewEntry::Projected {
                record,
                source,
                reply
            },
            &BTreeSet::new(),
        ),
        expected
    );
    assert_eq!(
        measure_with_projected_result(
            pending.iter().filter(|_| true),
            &current,
            record,
            source,
            reply
        ),
        counts
    );
    let [legacy] = pending;
    for (kind, preview) in [("legacy", &legacy), ("projected", &retained)] {
        // Keep the reservation guard: these retained shapes must not outgrow the line budget.
        assert!(
            preview.lines.len() <= PENDING_TASK_RESULT_PREVIEW_LINES,
            "{kind}"
        );
        assert_eq!(
            preview.lines.capacity(),
            PENDING_TASK_RESULT_PREVIEW_LINES,
            "{kind}"
        );
    }
    let pending = [legacy, retained];
    assert_eq!(
        render_pending_task_result_previews(pending.iter(), &current).unwrap(),
        expected
    );
    assert_eq!(
        pending_task_results_preview_measure(pending.iter(), &current),
        counts
    );
}

#[test]
fn inline_fields_collapse_unicode_whitespace_but_keep_non_whitespace() {
    for (input, expected) in [
        (" \t\r\n", ""),
        ("\u{85}a\u{b}\u{c}b\u{2028}c\u{2029}", "a b c"),
        ("a\u{200b}b\0c", "a\u{200b}b\0c"),
    ] {
        assert_eq!(
            PendingTaskResultInline(input).to_string(),
            expected,
            "input: {input:?}"
        );
    }
}
